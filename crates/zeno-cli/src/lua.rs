//! `zeno lua`: Lua run on a daemon once, and with `--watch` loaded there as an ephemeral
//! plugin (`docs/lua-plugins.md`, section 5.3).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::time::Duration;

use serde_json::{Value, json};
use zeno_daemon_proto::{self as daemon_proto, ConnectionKind};

use crate::args::{LuaCode, LuaTask, LuaWatch};
use crate::plugins::{Target, WINDOW_PATIENCE, resolve_daemon};
use crate::{Trouble, daemon, dial, environment, windowless};

/// What every `zeno lua` needs besides its own arguments.
pub(crate) struct Asked<'a> {
    pub socket: Option<&'a str>,
    pub no_window: bool,
    pub environment: &'a BTreeMap<String, String>,
    pub json: bool,
}

/// How long past a script's own timeout its answer is waited for: the daemon ends the script
/// at its timeout and then has to say so.
const ANSWER_MARGIN: Duration = Duration::from_secs(40);

/// How long past the window's own wait on a daemon its answer is waited for.
const RELAY_MARGIN: Duration = Duration::from_secs(10);

/// Exits 0 when the script ran or the watcher loaded, 5 when the script timed out, and 1 when
/// it failed or was refused.
pub(crate) fn run(
    task: &LuaTask,
    asked: &Asked,
    input: &mut impl Read,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let done = read(&task.code, input).and_then(|(source, chunk_name)| {
        let route = route(task, asked)?;
        match &task.watch {
            Some(watch) => watched(&route, watch, &source, &chunk_name, asked, out),
            None => ran(&route, task, source, chunk_name, asked, out),
        }
    });
    match done {
        Ok(()) => 0,
        Err(trouble) => crate::report(&trouble, asked.json, errors),
    }
}

/// The code, and what an error is to call it.
fn read(code: &LuaCode, input: &mut impl Read) -> Result<(String, String), Trouble> {
    match code {
        LuaCode::Inline(code) => Ok((code.clone(), "(command line)".to_string())),
        LuaCode::Stdin => {
            let mut source = String::new();
            input.read_to_string(&mut source).map_err(|error| {
                Trouble::Refused(format!("could not read Lua from standard input: {error}"))
            })?;
            Ok((source, "stdin".to_string()))
        }
        LuaCode::File(path) => {
            let source = std::fs::read_to_string(path).map_err(|error| {
                Trouble::Refused(format!("could not read {}: {error}", path.display()))
            })?;
            Ok((source, path.display().to_string()))
        }
    }
}

fn own_pane(asked: &Asked) -> Option<String> {
    asked.environment.get(environment::PANE_NAME).filter(|name| !name.is_empty()).cloned()
}

/// How the code gets to its daemon.
enum Route {
    /// Over the daemon's own socket.
    Direct(Target),
    /// Through the window, to a daemon the pane this runs in cannot dial: `daemon` names it, or
    /// is empty for the first on the window's own machine.
    Window { daemon: String, own_daemon: String },
}

/// The daemon of the pane this runs in and the SSH machine it is on, when that pane is one the
/// window reaches over SSH.
fn far_pane(asked: &Asked) -> Option<String> {
    use zeno_proto::response::Payload;
    own_pane(asked)?;
    if asked.no_window {
        return None;
    }
    let read = crate::read_window();
    let Ok(zeno_proto::Response { payload: Some(Payload::Window(window)) }) =
        dial::ask_within(&read, asked.socket, asked.environment, WINDOW_PATIENCE)
    else {
        return None;
    };
    dial::far_pane(&window, asked.environment).map(|machine| machine.daemon_id.clone())
}

/// Where the code goes: the daemon named, this pane's own with `--here`, and otherwise the
/// workstation's. A pane on an SSH machine can dial only its own daemon, so any other is asked
/// through the window.
fn route(task: &LuaTask, asked: &Asked) -> Result<Route, Trouble> {
    if !task.here
        && let Some(own_daemon) = far_pane(asked)
    {
        return Ok(Route::Window { daemon: task.daemon.clone().unwrap_or_default(), own_daemon });
    }
    resolve_daemon(task.daemon.as_deref(), asked.socket, asked.no_window, asked.environment)
        .map(Route::Direct)
}

/// Asks the window to run the code on a daemon it is attached to.
fn relayed(
    run: zeno_proto::RunLua,
    asked: &Asked,
    patience: Duration,
) -> Result<zeno_proto::response::Payload, Trouble> {
    use zeno_proto::response::Payload;
    let request = zeno_proto::Request::new(zeno_proto::request::Payload::RunLua(run));
    match dial::ask_within(&request, asked.socket, asked.environment, patience)?.payload {
        Some(Payload::Failure(failure)) => Err(Trouble::Refused(failure.reason)),
        Some(Payload::Unanswered(unanswered)) => Err(Trouble::Unanswered(unanswered.reason)),
        Some(payload) => Ok(payload),
        None => Err(Trouble::Refused(
            "the window answered with nothing. That is a bug in Zeno.".to_string(),
        )),
    }
}

fn connect(target: &Target) -> Result<std::os::unix::net::UnixStream, Trouble> {
    let (stream, welcome) = daemon::connect_welcomed(&target.socket, ConnectionKind::Control)?;
    let named = format!("the zeno-daemon on {}", target.machine);
    match daemon_proto::version::too_old(
        &named,
        welcome.protocol.as_ref(),
        daemon_proto::version::LUA_SCRIPTS,
        "run Lua it is given",
        "asked",
    ) {
        Some(refused) => Err(Trouble::Refused(refused)),
        None => Ok(stream),
    }
}

fn session(request: daemon_proto::session_request::Request) -> daemon_proto::request::Service {
    daemon_proto::request::Service::Session(daemon_proto::SessionRequest { request: Some(request) })
}

fn ran(
    route: &Route,
    task: &LuaTask,
    source: String,
    chunk_name: String,
    asked: &Asked,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    // The pane this runs in is the script's own only on the daemon that holds it.
    let on_own_daemon = match route {
        Route::Direct(target) => {
            task.daemon.is_none() && target.may_hold_caller(asked.socket, asked.environment)
        }
        Route::Window { daemon, own_daemon } => daemon == own_daemon,
    };
    let own = if on_own_daemon { own_pane(asked) } else { None };
    let timeout_ms = task.timeout_ms.unwrap_or(daemon_proto::LUA_TIMEOUT_DEFAULT_MS);
    if timeout_ms == 0 {
        return Err(Trouble::Refused(
            "--timeout 0 gives the script no time at all: give it a time, as --timeout 30s"
                .to_string(),
        ));
    }
    if timeout_ms > daemon_proto::LUA_TIMEOUT_MOST_MS {
        return Err(Trouble::Refused(format!(
            "--timeout is at most {}s: a script that takes longer belongs in a plugin, or in \
             `zeno lua --watch`",
            daemon_proto::LUA_TIMEOUT_MOST_MS / 1000
        )));
    }
    let pane = task.pane.clone().or(own);
    let patience = Duration::from_millis(timeout_ms).saturating_add(ANSWER_MARGIN);
    let outcome = match route {
        Route::Direct(target) => ran_at(
            target,
            daemon_proto::session_request::RunLua {
                source,
                chunk_name,
                pane,
                timeout_ms,
                json: asked.json,
            },
            patience,
        )?,
        Route::Window { daemon, .. } => {
            let run = zeno_proto::RunLua {
                daemon_id: daemon.clone(),
                source,
                chunk_name,
                pane,
                timeout_ms,
                json: asked.json,
                watch: None,
            };
            // The window waits on the daemon as this would, and then has to say so.
            match relayed(run, asked, patience.saturating_add(RELAY_MARGIN))? {
                zeno_proto::response::Payload::LuaRan(ran) => daemon_proto::PluginActionOutcome {
                    stdout: ran.stdout,
                    stderr: ran.stderr,
                    exit: ran.exit,
                    json: ran.json,
                },
                other => return Err(unexpected(&other)),
            }
        }
    };
    let result: Option<Value> =
        outcome.json.as_deref().and_then(|json| serde_json::from_str(json).ok());
    if asked.json {
        let _ = writeln!(out, "{}", json!({ "result": result, "output": outcome.stdout }));
    } else {
        let _ = write!(out, "{}", outcome.stdout);
        match &result {
            None | Some(Value::Null) => {}
            Some(Value::String(text)) => {
                let _ = writeln!(out, "{text}");
            }
            Some(other) => {
                let _ = writeln!(out, "{other:#}");
            }
        }
    }
    let why = outcome.stderr.trim_end().to_string();
    match outcome.exit {
        0 => Ok(()),
        daemon_proto::LUA_TIMED_OUT_EXIT => Err(Trouble::TimedOut(format!(
            "the script did not end within {}, so it was ended: --timeout gives it longer",
            spoken(timeout_ms)
        ))),
        _ => Err(Trouble::Refused(why)),
    }
}

fn ran_at(
    target: &Target,
    run: daemon_proto::session_request::RunLua,
    patience: Duration,
) -> Result<daemon_proto::PluginActionOutcome, Trouble> {
    let request = daemon_proto::session_request::Request::RunLua(run);
    let answer =
        windowless::answered_within(connect(target)?, &target.socket, session(request), patience)?;
    match (answer.outcome(), answer.detail) {
        (daemon_proto::Outcome::Done, Some(daemon_proto::answer::Detail::LuaRan(outcome))) => {
            Ok(outcome)
        }
        (daemon_proto::Outcome::Done, other) => Err(Trouble::Refused(format!(
            "the daemon answered with {other:?} rather than what the script ran to. That is a \
             bug in the daemon."
        ))),
        _ => Err(Trouble::Refused(answer.reason)),
    }
}

fn unexpected(payload: &zeno_proto::response::Payload) -> Trouble {
    Trouble::Refused(format!(
        "the window answered with {} rather than what the Lua came to. That is a bug in Zeno.",
        crate::render::named(payload)
    ))
}

fn spoken(time_ms: u64) -> String {
    if time_ms.is_multiple_of(1000) {
        format!("{}s", time_ms / 1000)
    } else {
        format!("{time_ms}ms")
    }
}

/// What ends the watcher, from what was typed and where: the pane it runs in unless detached,
/// the pane named, a time, or nothing when that was asked for outright.
fn lifetime(
    route: &Route,
    watch: &LuaWatch,
    asked: &Asked,
) -> Result<(Option<String>, Option<u64>), Trouble> {
    let elsewhere = match route {
        Route::Direct(target) => !target.may_hold_caller(asked.socket, asked.environment),
        Route::Window { .. } => false,
    };
    let own = own_pane(asked).filter(|_| !elsewhere);
    let owner_pane = match &watch.until_pane_closed {
        Some(Some(pane)) => Some(pane.clone()),
        Some(None) => Some(own.ok_or_else(|| {
            Trouble::Refused(format!(
                "--until-pane-closed with no pane means the pane this runs in, and this is not \
                 running in one{}. Name the pane: --until-pane-closed <pane>.",
                if elsewhere { " of that Zeno's" } else { "" }
            ))
        })?),
        None if watch.detached => None,
        None => own,
    };
    if owner_pane.is_none() && watch.ttl_ms.is_none() && !watch.no_ttl {
        let why = if watch.detached {
            "with --detached"
        } else if elsewhere {
            "from outside that Zeno's panes"
        } else {
            "outside any pane"
        };
        return Err(Trouble::Refused(format!(
            "a watcher started {why} is tied to no pane, so it needs to be told how long \
             to run. Add --ttl <time> (as --ttl 4h), --until-pane-closed <pane>, or --no-ttl to \
             keep it until `zeno plugin stop` names it."
        )));
    }
    Ok((owner_pane, watch.ttl_ms))
}

/// A name nobody gave: `lua_` and four letters.
fn minted() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.subsec_nanos());
    let mut seed = u64::from(now) ^ (u64::from(std::process::id()) << 32);
    let mut name = String::from("lua_");
    for _ in 0..4 {
        // A step of SplitMix64, which spreads the clock's low bits over every letter.
        seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = seed;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let letter = u8::try_from((mixed ^ (mixed >> 31)) % 26).unwrap_or(0);
        name.push(char::from(b'a' + letter));
    }
    name
}

/// A watcher that loaded, and where.
struct Loaded {
    report: daemon_proto::PluginReport,
    machine: String,
    daemon: String,
}

fn watched(
    route: &Route,
    watch: &LuaWatch,
    source: &str,
    chunk_name: &str,
    asked: &Asked,
    out: &mut impl Write,
) -> Result<(), Trouble> {
    let (owner_pane, ttl_ms) = lifetime(route, watch, asked)?;
    let name = watch.name.clone().unwrap_or_else(minted);
    let loaded = match route {
        Route::Direct(target) => watched_at(
            target,
            daemon_proto::session_request::WatchLua {
                name,
                source: source.to_string(),
                owner_pane,
                ttl_ms,
            },
        ),
        Route::Window { daemon, .. } => {
            let run = zeno_proto::RunLua {
                daemon_id: daemon.clone(),
                source: source.to_string(),
                watch: Some(zeno_proto::LuaWatch { name, owner_pane, ttl_ms }),
                ..zeno_proto::RunLua::default()
            };
            match relayed(run, asked, ANSWER_MARGIN.saturating_add(RELAY_MARGIN)) {
                Ok(zeno_proto::response::Payload::LuaWatched(watched)) => Ok(Loaded {
                    report: daemon_proto::PluginReport {
                        name: watched.name,
                        owner_pane: watched.owner_pane,
                        expires_at_ms: watched.expires_at_ms,
                        ..daemon_proto::PluginReport::default()
                    },
                    machine: format!("the daemon {}", watched.daemon_id),
                    daemon: watched.daemon_id,
                }),
                Ok(other) => Err(unexpected(&other)),
                Err(trouble) => Err(trouble),
            }
        }
    };
    let Loaded { report, machine, daemon } = loaded.map_err(|trouble| match trouble {
        // The daemon loaded the code as the plugin's init.lua, and names it so in an error.
        Trouble::Refused(why) => {
            Trouble::Refused(why.replace("init.lua:", &format!("{chunk_name}:")))
        }
        other => other,
    })?;
    if asked.json {
        let document = json!({
            "name": report.name,
            "machine": machine,
            "daemon": daemon,
            "owner_pane": (!report.owner_pane.is_empty()).then_some(&report.owner_pane),
            "expires_at_ms": report.expires_at_ms,
        });
        let _ = writeln!(out, "{document}");
        return Ok(());
    }
    let ends = crate::plugins::lifetime(&report);
    let ends = if ends.is_empty() {
        "until it is stopped or its daemon ends".to_string()
    } else {
        ends.join(" and ")
    };
    let _ = writeln!(out, "Loaded `{}` on {machine}. It runs {ends}.", report.name);
    let _ = writeln!(out, "Stop it with `zeno plugin stop {}`.", report.name);
    Ok(())
}

fn watched_at(
    target: &Target,
    watch: daemon_proto::session_request::WatchLua,
) -> Result<Loaded, Trouble> {
    let request = daemon_proto::session_request::Request::WatchLua(watch);
    let answer = windowless::answered(connect(target)?, &target.socket, session(request))?;
    match (answer.outcome(), answer.detail) {
        (daemon_proto::Outcome::Done, Some(daemon_proto::answer::Detail::PluginStatus(report))) => {
            Ok(Loaded {
                report,
                machine: target.machine.clone(),
                daemon: target.socket.display().to_string(),
            })
        }
        _ => Err(Trouble::Refused(answer.reason)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asked(environment: &BTreeMap<String, String>) -> Asked<'_> {
        Asked { socket: None, no_window: true, environment, json: false }
    }

    fn watch() -> LuaWatch {
        LuaWatch {
            name: None,
            detached: false,
            ttl_ms: None,
            no_ttl: false,
            until_pane_closed: None,
        }
    }

    fn ends(watch: &LuaWatch, asked: &Asked) -> Result<(Option<String>, Option<u64>), Trouble> {
        let own = Route::Direct(Target::direct("this machine".into(), "/tmp/own.sock".into()));
        lifetime(&own, watch, asked)
    }

    #[test]
    fn a_watcher_in_a_pane_is_tied_to_it_and_given_no_time() {
        let in_pane = BTreeMap::from([(environment::PANE_NAME.to_string(), "p1".to_string())]);
        assert_eq!(ends(&watch(), &asked(&in_pane)).ok(), Some((Some("p1".to_string()), None)));
        let other = LuaWatch { until_pane_closed: Some(Some("otter".into())), ..watch() };
        assert_eq!(ends(&other, &asked(&in_pane)).ok(), Some((Some("otter".to_string()), None)));
        let timed = LuaWatch { ttl_ms: Some(1000), ..watch() };
        assert_eq!(ends(&timed, &asked(&in_pane)).ok(), Some((Some("p1".to_string()), Some(1000))));
    }

    #[test]
    fn a_watcher_tied_to_no_pane_must_say_how_long_it_runs() {
        let nowhere = BTreeMap::new();
        let in_pane = BTreeMap::from([(environment::PANE_NAME.to_string(), "p1".to_string())]);
        let detached = LuaWatch { detached: true, ..watch() };
        for (watch, environment) in [(watch(), &nowhere), (detached.clone(), &in_pane)] {
            let Err(Trouble::Refused(why)) = ends(&watch, &asked(environment)) else {
                panic!("a watcher with no end was accepted");
            };
            assert!(why.contains("--ttl") && why.contains("--no-ttl"), "{why}");
        }
        let kept = LuaWatch { no_ttl: true, ..detached.clone() };
        assert_eq!(ends(&kept, &asked(&in_pane)).ok(), Some((None, None)));
        let timed = LuaWatch { ttl_ms: Some(5), ..detached };
        assert_eq!(ends(&timed, &asked(&nowhere)).ok(), Some((None, Some(5))));
        let own = LuaWatch { until_pane_closed: Some(None), ..watch() };
        assert!(ends(&own, &asked(&nowhere)).is_err());
    }

    #[test]
    fn a_minted_name_is_one_a_plugin_may_have() {
        let name = minted();
        assert_eq!(name.len(), 8, "{name}");
        assert!(name.starts_with("lua_"), "{name}");
        assert!(name[4..].bytes().all(|letter| letter.is_ascii_lowercase()), "{name}");
    }
}
