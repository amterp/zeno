use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use muster_daemon_proto as proto;
use muster_lua::command::{CORE_CLI_COMMANDS, CommandSpec, CommandTarget, Param, ParamType};
use muster_lua::host::PluginId;
use sha2::{Digest, Sha256};

use super::{Target, ask};
use crate::{Trouble, daemon, environment};

fn target(environment: &BTreeMap<String, String>) -> Result<Target, Trouble> {
    Ok(Target {
        machine: "this machine".to_string(),
        socket: daemon::socket_or_refusal(environment)?,
    })
}

pub(crate) fn command(
    argv: &[String],
    environment: &BTreeMap<String, String>,
    cwd: Option<&Path>,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let (specs, stale) = command_catalog(environment);
    let Some((name, words)) = argv.split_first() else { return 2 };
    let spec = specs.iter().find(|spec| spec.name == *name);
    let json = json || spec.is_some_and(|spec| spec.json_requested(words));
    let help = spec.and_then(|spec| spec.command_help(words).ok().flatten());
    if stale && let Some(help) = &help {
        let _ = write!(out, "{help}");
        let _ = writeln!(errors, "Cached command help may be stale.");
        return 0;
    }
    let reply = target(environment).and_then(|target| {
        ask(
            &target,
            proto::session_request::Request::RunPluginCommand(proto::RunPluginCommand {
                argv: argv.to_vec(),
                cwd: cwd.map_or_else(String::new, |cwd| cwd.to_string_lossy().into_owned()),
                pane: environment.get("MUSTER_PANE").cloned().filter(|pane| !pane.is_empty()),
                json,
            }),
        )
    });
    let outcome = match reply {
        Ok(reply) if reply.outcome() != proto::Outcome::Done => {
            let trouble = match reply.reason.strip_prefix(proto::PLUGIN_ACTION_UNKNOWN) {
                Some(why) => Trouble::Unanswered(why.to_owned()),
                None => Trouble::Refused(reply.reason),
            };
            return crate::report(&trouble, json, errors);
        }
        Ok(reply) => match reply.detail {
            Some(proto::answer::Detail::PluginCommandOutcome(outcome)) => outcome,
            _ => {
                return crate::report(
                    &Trouble::Unanswered("the daemon sent no plugin command result".to_string()),
                    json,
                    errors,
                );
            }
        },
        Err(trouble) => return crate::report(&trouble, json, errors),
    };

    if json && help.is_none() {
        let doc = outcome
            .json
            .as_ref()
            .and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
            .unwrap_or_else(|| {
                serde_json::json!({
                    "stdout": outcome.stdout, "stderr": outcome.stderr, "exit": outcome.exit,
                })
            });
        let _ = writeln!(out, "{doc}");
    } else {
        if !outcome.stdout.is_empty() {
            let _ = writeln!(out, "{}", outcome.stdout.trim_end_matches('\n'));
        }
        if !outcome.stderr.is_empty() {
            let _ = writeln!(errors, "{}", outcome.stderr.trim_end_matches('\n'));
        }
    }
    outcome.exit
}

pub(crate) fn root_help(
    help: &clap::Error,
    environment: &BTreeMap<String, String>,
    out: &mut impl Write,
) -> i32 {
    let _ = write!(out, "{help}");
    let (commands, stale) = command_catalog(environment);
    if !commands.is_empty() {
        let heading = if stale { "Plugin commands (cached):" } else { "Plugin commands:" };
        let _ = writeln!(out, "\n{heading}");
        for spec in commands {
            let summary: String =
                spec.summary.chars().filter(|character| !character.is_control()).collect();
            let _ = writeln!(out, "  {:<14} {summary}", spec.name);
        }
    }
    help.exit_code()
}

pub(crate) fn command_catalog(environment: &BTreeMap<String, String>) -> (Vec<CommandSpec>, bool) {
    let Ok(target) = target(environment) else { return (Vec::new(), false) };
    let path = cache_file(environment, &target.socket);
    if let Ok(reply) = ask(
        &target,
        proto::session_request::Request::ListPluginCommands(proto::ListPluginCommands {}),
    ) && let Some(proto::answer::Detail::PluginCommands(catalog)) = reply.detail
    {
        let mut specs: Vec<_> = catalog
            .commands
            .into_iter()
            .filter_map(spec)
            .filter(|spec| !CORE_CLI_COMMANDS.contains(&spec.name.as_str()))
            .collect();
        specs.sort_by(|left, right| left.name.cmp(&right.name));
        if let Some(path) = path {
            let _ = cache(&path, &specs);
        }
        return (specs, false);
    }
    let commands = path
        .and_then(|file| fs::read(file).ok())
        .and_then(|bytes| serde_json::from_slice::<Vec<CommandSpec>>(&bytes).ok())
        .unwrap_or_default();
    (commands, true)
}

fn cache_file(environment: &BTreeMap<String, String>, socket: &Path) -> Option<PathBuf> {
    let home = environment::muster_home(environment)?;
    let socket_key = Sha256::digest(socket.as_os_str().as_encoded_bytes());
    Some(Path::new(&home).join("state/plugin-commands").join(format!("{socket_key:x}.json")))
}

fn cache(path: &Path, specs: &[CommandSpec]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&temporary, serde_json::to_vec(specs)?)?;
    let moved = fs::rename(&temporary, path);
    if moved.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    moved
}

fn spec(wire: proto::PluginCommandSpec) -> Option<CommandSpec> {
    let plugin = PluginId::new(&wire.plugin).ok()?;
    let flags = wire.flags.into_iter().map(param).collect::<Option<Vec<_>>>()?;
    let args = wire.args.into_iter().map(param).collect::<Option<Vec<_>>>()?;
    Some(CommandSpec {
        name: wire.name,
        plugin,
        summary: wire.summary,
        flags,
        args,
        subcommands: wire.subcommands.into_iter().filter_map(spec).collect(),
        // Not on the wire: the daemon asked decides where a command runs.
        target: CommandTarget::default(),
    })
}

fn param(wire: proto::PluginParam) -> Option<Param> {
    Some(Param {
        name: wire.name,
        kind: ParamType::parse(&wire.r#type)?,
        values: wire.values,
        required: wire.required,
        default: wire.default_json.and_then(|json| serde_json::from_str(&json).ok()),
        help: wire.help,
        repeatable: wire.repeatable,
        variadic: wire.variadic,
    })
}
