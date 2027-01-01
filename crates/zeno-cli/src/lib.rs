//! `zeno`, the command: what a script and an agent use instead of a keyboard.
//!
//! A pure client. It turns argv into a `Request`, dials a window, and renders what comes back -
//! and it decides nothing else, because everything a caller can ask for is already a message the
//! app's own chords and menu items send (architecture.md, one action path). A CLI that worked out
//! for itself which pane to split, or what a window looks like, would be a second Zeno that
//! could be wrong.
//!
//! The one exception is a window that is not there. Then what agents are doing, what a pane
//! printed, typing into one and waiting on one are asked of this machine's daemon instead
//! (`windowless`), by the same rules the window applies, which is why they live where both can
//! reach them rather than here.
//!
//! It links the schemas and the core's pure rules, and nothing that reaches libghostty. That is
//! not tidiness: libghostty-vt is a dylib the app and the daemon carry, and this is the one part
//! of Zeno somebody copies onto a machine that has never heard of it.

use std::collections::BTreeMap;
use std::io::{IsTerminal, Read, Write};
use std::path::Path;

pub mod args;
mod canvas;
mod config_check;
mod copy;
pub mod daemon;
mod detection;
pub mod diagram;
pub mod dial;
pub mod docs;
pub mod environment;
pub mod events;
mod files;
mod forward;
pub mod harness;
mod input;
mod links;
mod lua;
pub mod messaging;
pub mod opening;
mod package;
pub mod pane_type;
#[cfg(test)]
mod parity;
mod plugins;
mod redraw;
mod relay;
mod reload;
pub mod render;
mod schedule;
mod setup;
mod starting;
mod telemetry;
mod themes;
mod ui;
pub mod usage;
pub mod windowless;
mod workspace;

/// Why a run ended without an answer.
///
/// Kept apart because a caller does different things about them, and the difference is about
/// whether the request happened rather than about what went wrong. Nobody was asked, so sending
/// it again costs nothing. It was refused, so sending it again earns the same refusal. Or it
/// landed and what came of it is unknown - and that is the one where sending it again is how a
/// pane receives the same instruction twice.
#[derive(Debug)]
pub enum Trouble {
    /// This CLI or the window said no.
    Refused(String),
    /// There was no window to ask.
    Unreachable(String),
    /// [`Trouble::Unreachable`], for the one case this machine's daemon may answer in the
    /// window's place: no window answered at all, rather than several answering or the one the
    /// caller named being missing. `silent` names the windows that took the connection and did
    /// not answer in time, so an answer from the daemon can say why it came from there.
    NoWindow { reason: String, silent: Vec<String> },
    /// A window took the request and this command cannot say what came of it - because the
    /// window never answered, or because the daemon behind it never answered the window.
    Unanswered(String),
    /// [`Trouble::Unanswered`], for a request that makes a pane: the pane it may have made, under
    /// the name the window gave it, so a caller can find it or close it rather than make another.
    MayHaveMade { reason: String, pane: String },
    /// A wait ran out before what it was waiting for happened. Waiting changes nothing, so
    /// waiting again is harmless.
    TimedOut(String),
    /// Done, with nobody there to hear it: a message posted that woke no live participant
    /// (MIP-4, section 4; Fencil: messaging-push-wakes-and-coalescing). The answer is printed as
    /// any other, so a script that only wants it
    /// posted reads it the same way, and one that wants it heard branches on the code.
    Unheard(String),
}

impl Trouble {
    /// What the process exits with, which is the only part of this a script can branch on without
    /// reading English.
    ///
    /// 2 is missing on purpose: it is clap's own code for a command line it could not read, and
    /// giving it a second meaning here would make an unparseable line and a working one
    /// indistinguishable to a script.
    pub fn code(&self) -> i32 {
        match self {
            Trouble::Refused(_) => 1,
            Trouble::Unreachable(_) | Trouble::NoWindow { .. } => 3,
            Trouble::Unanswered(_) | Trouble::MayHaveMade { .. } => 4,
            Trouble::TimedOut(_) => 5,
            Trouble::Unheard(_) => 6,
        }
    }

    pub fn detail(&self) -> &str {
        match self {
            Trouble::Refused(detail)
            | Trouble::Unreachable(detail)
            | Trouble::NoWindow { reason: detail, .. }
            | Trouble::Unanswered(detail)
            | Trouble::MayHaveMade { reason: detail, .. }
            | Trouble::TimedOut(detail)
            | Trouble::Unheard(detail) => detail,
        }
    }
}

/// One run of the command, start to finish.
///
/// Takes its argv, its environment, the directory it was run in and all three streams rather
/// than reaching for them, so that a test says what it is testing - and so the one place that
/// touches the process is `main`. The exception is a command line clap refused: clap renders
/// those itself, to the stream and in the shape its own conventions call for, and re-rendering
/// them here would be a worse version of a good error.
pub fn run(
    argv: &[String],
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
    input: &mut impl Read,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    run_command(argv, environment, here, input, out, errors, None, |out, document| {
        canvas::write_original(document, false, out)
    })
}

/// A process stdout can filter ANSI escapes in normal CLI output. A canvas read writes
/// directly to the same stream so both text and image bytes arrive intact.
pub fn run_with_stdout(
    argv: &[String],
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
    input: &mut impl Read,
    out: &mut anstream::AutoStream<std::io::Stdout>,
    errors: &mut impl Write,
) -> i32 {
    use std::os::fd::AsRawFd as _;

    let stdout_fd = Some(out.as_inner().as_raw_fd());
    run_command(argv, environment, here, input, out, errors, stdout_fd, |out, document| {
        let stdout = out.as_inner();
        canvas::write_original(document, stdout.is_terminal(), &mut stdout.lock())
    })
}

// One arm per kind of command, which is the dispatch read in one place.
#[allow(clippy::too_many_lines)]
#[allow(clippy::too_many_arguments)]
fn run_command<W: Write>(
    argv: &[String],
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
    input: &mut impl Read,
    out: &mut W,
    errors: &mut impl Write,
    stdout_fd: Option<std::os::fd::RawFd>,
    print_canvas: impl FnOnce(&mut W, &zeno_proto::CanvasDocument) -> Result<(), Trouble>,
) -> i32 {
    if let [command, rest @ ..] = argv
        && command == "__app-setup"
    {
        return setup::run(rest, environment, out, errors);
    }
    let invocation = match args::parse(argv, environment, here) {
        Ok(invocation) => invocation,
        Err(args::Failure::Usage(error)) => {
            if matches!(argv, [word] if matches!(word.as_str(), "--help" | "-h" | "help")) {
                return plugins::root_help(&error, environment, out);
            }
            let _ = error.print();
            return error.exit_code();
        }
        Err(args::Failure::Refused(refusal)) => {
            return report(&Trouble::Refused(refusal), false, errors);
        }
    };
    let json = invocation.json;
    // Read before the match takes the request out of it, so that "did the caller name a window"
    // is still answerable below.
    let named = invocation.socket.clone();
    let no_window = invocation.no_window;
    if named.is_some()
        && let Some((command, chosen_by)) = invocation.asking.chosen_without_a_window()
    {
        let trouble = Trouble::Refused(format!(
            "{command} is not carried out by a window, so --socket cannot say which Zeno it is \
             about. {chosen_by} can."
        ));
        return report(&trouble, json, errors);
    }

    let names_one_zeno = || match &named {
        None if !no_window => dial::refuse_two_zenos(environment),
        _ => Ok(()),
    };
    if invocation.asking.may_pass_its_window_by()
        && let Err(trouble) = names_one_zeno()
    {
        return report(&trouble, json, errors);
    }

    let of_the_named;
    let daemons_environment = match &named {
        Some(socket) if invocation.asking.asks_a_pane_type() => {
            match dial::environment_of(socket, environment) {
                Ok(found) => {
                    of_the_named = found;
                    &of_the_named
                }
                Err(trouble) => return report(&trouble, json, errors),
            }
        }
        _ => environment,
    };

    let mut request = match invocation.asking {
        args::Asking::Ui(command) => {
            return match ui::run(command, environment, here, out) {
                Ok(()) => 0,
                Err(trouble) => report(&trouble, json, errors),
            };
        }

        args::Asking::Print(text) => {
            if let Some(shell) = args::completion_shell(argv) {
                let (specs, stale) = plugins::command_catalog(environment);
                if !specs.is_empty() {
                    let _ = write!(out, "{}", args::completions(shell, &specs));
                    if stale {
                        let _ =
                            writeln!(out, "\n# Cached plugin command completions may be stale.");
                    }
                    return 0;
                }
            }
            let _ = writeln!(out, "{}", text.trim_end());
            return 0;
        }
        args::Asking::Plugin(task) => {
            let socket = named.as_deref();
            return plugins::run(&task, socket, no_window, environment, json, out, errors);
        }
        args::Asking::Lua(task) => {
            let asked = lua::Asked { socket: named.as_deref(), no_window, environment, json };
            return lua::run(&task, &asked, input, out, errors);
        }
        args::Asking::Package(task) => {
            return package::run(&task, environment, here, json, out, errors);
        }
        args::Asking::ListThemes => {
            return finish(themes::list(environment, json), json, out, errors);
        }
        args::Asking::Action(task) => {
            return plugins::action(
                &task,
                named.as_deref(),
                no_window,
                here,
                environment,
                json,
                out,
                errors,
            );
        }
        args::Asking::Schedule(task) => {
            let asked =
                schedule::Asked { socket: named.as_deref(), no_window, environment, here, json };
            return schedule::run(&task, &asked, out, errors);
        }
        args::Asking::Telemetry(task) => {
            let asked = telemetry::Asked { socket: named.as_deref(), no_window, environment, json };
            return telemetry::run(&task, &asked, out, errors);
        }
        args::Asking::Reload { request, all } => {
            let result = if no_window {
                reload::headless(environment, &reload::Headless::of_reload(all, json))
            } else {
                match dial::ask(&request, named.as_deref(), environment) {
                    Err(Trouble::NoWindow { silent, .. })
                        if named.is_none() && request.window.is_empty() && silent.is_empty() =>
                    {
                        reload::headless(environment, &reload::Headless::of_reload(all, json))
                    }
                    Ok(response) => answer_here(&response, json, environment),
                    Err(trouble) => Err(trouble),
                }
            };
            return finish(result, json, out, errors);
        }
        args::Asking::PluginCommand(words) => {
            return plugins::command(&words, environment, here, json, out, errors);
        }
        args::Asking::Forward(task) => {
            let rendered = forward::run(task, environment, json);
            return finish(rendered, json, out, errors);
        }
        args::Asking::Links(command) => {
            let rendered = links::run(&command, environment, json);
            return finish(rendered, json, out, errors);
        }
        args::Asking::OpenForward(request) => {
            let rendered = if no_window {
                Err(Trouble::Refused("opening a pane's port needs a Zeno window".into()))
            } else {
                forward::open(&request, named.as_deref(), environment, json)
            };
            return finish(rendered, json, out, errors);
        }
        args::Asking::Copy { from, to } => {
            let rendered = copy::run(&from, &to, here, environment).map(|()| {
                if json { serde_json::json!({ "copied": true }).to_string() } else { String::new() }
            });
            return finish(rendered, json, out, errors);
        }
        args::Asking::Install { harness: name, dry_run } => {
            return match harness::install(&name, dry_run, json, environment, out, errors) {
                Ok(()) => 0,
                Err(trouble) => report(&trouble, json, errors),
            };
        }
        args::Asking::RefreshAdapter { refreshing, login } => {
            return match harness::refresh(&refreshing, login, json, environment, out, errors) {
                Ok(()) => 0,
                Err(trouble) => report(&trouble, json, errors),
            };
        }
        args::Asking::CopyReminders => {
            let reminders = harness::copy_reminders(environment);
            if !reminders.is_empty() {
                let _ = writeln!(out, "{reminders}");
            }
            return 0;
        }
        args::Asking::ListHarnesses => {
            return match harness::listing::list(environment, json, out) {
                Ok(()) => 0,
                Err(trouble) => report(&trouble, json, errors),
            };
        }
        args::Asking::CheckConfig(path) => {
            return config_check::run(path.as_deref(), environment, json, out, errors);
        }
        args::Asking::CheckManifest(path) => {
            return match harness::listing::check(&path, environment, json, out) {
                Ok(()) => 0,
                Err(trouble) => report(&trouble, json, errors),
            };
        }
        asking @ (args::Asking::MakeWindow(_)
        | args::Asking::ReopenWindow(_)
        | args::Asking::CloseWindow(_)
        | args::Asking::ChangeWindow { .. }) => {
            return match about_a_window(asking, named.as_deref(), no_window, environment) {
                Ok(answer) => {
                    // The name alone, with nothing around it, for the reason `pane new` prints a
                    // bare pane name: it is what the next command takes. The socket reaches the
                    // app rather than one window, so it is in the JSON for a script that wants it.
                    let _ = writeln!(
                        out,
                        "{}",
                        if json {
                            answer.to_string()
                        } else {
                            answer["window"].as_str().unwrap_or_default().to_string()
                        }
                    );
                    0
                }
                Err(trouble) => report(&trouble, json, errors),
            };
        }
        args::Asking::Watch { request, timeout } => {
            // Never asked around, unlike a read. A watch is one connection held open, and a
            // caller with several windows listening names one with --socket.
            for note in context_unsaid(&request, named.as_deref(), no_window, environment) {
                say_note(&note, json, errors);
            }
            let answers = follow(&request, named.as_deref(), no_window, environment)
                .map(|followed| say_passed_over(followed, json, errors));
            return watch(&request, timeout, answers, json, out, errors);
        }
        args::Asking::WatchLayout { watch, read } => {
            return redraw::run(
                &watch,
                &read,
                named.as_deref(),
                no_window,
                environment,
                json,
                out,
                errors,
            );
        }
        args::Asking::Survey { closed } => {
            let answers = match named {
                Some(socket) => match dial::ask(&read_window(), Some(&socket), environment) {
                    Ok(answer) => vec![(socket, Ok(answer))],
                    Err(trouble) => return report(&trouble, json, errors),
                },
                None => dial::survey(environment, &read_window()),
            };
            let here = environment.get(environment::WINDOW_SOCKET).filter(|path| !path.is_empty());
            let text = render::windows(&answers, here.map(String::as_str), closed, json);
            let _ = writeln!(out, "{}", text.trim_end());
            return 0;
        }
        args::Asking::Message(messaging) if messaging.follow => {
            return match messaging::follow(&messaging, environment, json, out) {
                Ok(()) => 0,
                Err(trouble) => report(&trouble, json, errors),
            };
        }
        args::Asking::Message(messaging) => {
            let rendered = messaging::run(*messaging, environment, input, json);
            return finish(rendered, json, out, errors);
        }
        args::Asking::Events => {
            return match events::run(environment, json, out, stdout_fd) {
                Ok(()) => 0,
                Err(trouble) => report(&trouble, json, errors),
            };
        }
        args::Asking::PaneType(task) => {
            let ran = pane_type::run(task, here, daemons_environment, json);
            return finish(ran, json, out, errors);
        }
        args::Asking::Send(request) => request,
        args::Asking::ReorderTab(reorder) => {
            let verb = zeno_api::workspace_request::change::Request::TabReorder(*reorder);
            let answer = workspace::ask(environment, "tab.reorder", verb, "", false)
                .expect("reorder uses the daemon");
            return finish(
                answer.and_then(|response| answer_here(&response, json, environment)),
                json,
                out,
                errors,
            );
        }
        args::Asking::WorkspaceVerb { name, verb, window } => {
            if named.is_some() {
                let trouble = Trouble::Refused(format!(
                    "{name} asks the workstation daemon. Use ZENO_DAEMON_SOCKET to select it."
                ));
                return report(&trouble, json, errors);
            }
            let answer = workspace::ask(environment, name, *verb, &window, false)
                .expect("this workspace verb requires an answer");
            return finish(
                answer.and_then(|response| answer_here(&response, json, environment)),
                json,
                out,
                errors,
            );
        }
        args::Asking::RestartPaneType { pane, start_over } => {
            let answer = workspace::restart_type(daemons_environment, &pane, start_over);
            return finish(
                answer.and_then(|response| answer_here(&response, json, daemons_environment)),
                json,
                out,
                errors,
            );
        }
        args::Asking::WorkspaceNewPane { mut request, focus, from_pane, explicit_pane } => {
            let environment = daemons_environment;
            // The pane this runs in is no pane of a Zeno named with --socket.
            let from_pane = from_pane
                .filter(|_| explicit_pane || environment.contains_key(environment::PANE_NAME));
            let r#type = request.r#type.clone().unwrap_or_default();
            let args_json = &mut request.args_json;
            if let Err(trouble) = pane_type::read_files(&r#type, args_json, here, environment) {
                return report(&trouble, json, errors);
            }
            let answer = workspace::new_pane(
                environment,
                *request,
                focus,
                from_pane.as_deref(),
                explicit_pane,
            );
            return finish(
                answer.and_then(|response| answer_here(&response, json, environment)),
                json,
                out,
                errors,
            );
        }
        args::Asking::CanvasFrom { mut request, from } => {
            if let Err(trouble) = canvas::load(&mut request, &from, input) {
                return report(&trouble, json, errors);
            }
            request
        }
        args::Asking::ReadCanvas { request, output } => {
            let read = answered_anywhere(&request, named.as_deref(), environment, no_window)
                .and_then(|(answer, silent)| {
                    let Some(zeno_proto::response::Payload::CanvasRead(read)) = &answer.payload
                    else {
                        render::answer(&answer, json)?;
                        return Err(Trouble::Refused(
                            "the request did not return a canvas document".into(),
                        ));
                    };
                    let document = read.document.as_ref().ok_or_else(|| {
                        Trouble::Refused("the answer did not contain a canvas document".into())
                    })?;
                    if let Some(path) = output {
                        canvas::write_file(path.as_path(), &document.body)?;
                    } else if !json {
                        print_canvas(out, document)?;
                    }
                    let text = if json { render::answer(&answer, true)? } else { String::new() };
                    Ok(noted_answer(text, &silent, json, errors))
                });
            return finish(read, json, out, errors);
        }
        args::Asking::ScreenshotCanvas { request, out: path } => {
            let taken = answered_anywhere(&request, named.as_deref(), environment, no_window)
                .and_then(|(answer, silent)| {
                    let Some(zeno_proto::response::Payload::CanvasScreenshot(shot)) =
                        &answer.payload
                    else {
                        render::answer(&answer, json)?;
                        return Err(Trouble::Refused(
                            "the request did not return a canvas screenshot".into(),
                        ));
                    };
                    zeno_core::canvas::check_screenshot(&shot.png).map_err(Trouble::Refused)?;
                    canvas::write_file(path.as_path(), &shot.png)?;
                    let text = if json {
                        serde_json::json!({
                            "out": path.display().to_string(),
                            "width_px": shot.width_px,
                            "height_px": shot.height_px,
                            "size_bytes": shot.png.len(),
                        })
                        .to_string()
                    } else {
                        String::new()
                    };
                    Ok(noted_answer(text, &silent, json, errors))
                });
            return finish(taken, json, out, errors);
        }
        args::Asking::ScreenshotWindow { request, out: path } => {
            let taken = answered_anywhere(&request, named.as_deref(), environment, no_window)
                .and_then(|(answer, silent)| {
                    let Some(zeno_proto::response::Payload::WindowScreenshot(shot)) =
                        &answer.payload
                    else {
                        render::answer(&answer, json)?;
                        return Err(Trouble::Refused(
                            "the request did not return a window screenshot".into(),
                        ));
                    };
                    zeno_core::canvas::check_screenshot(&shot.png).map_err(Trouble::Refused)?;
                    canvas::write_file(path.as_path(), &shot.png)?;
                    let text = if json {
                        serde_json::json!({
                            "out": path.display().to_string(),
                            "width_px": shot.width_px,
                            "height_px": shot.height_px,
                            "width_points": shot.width_points,
                            "height_points": shot.height_points,
                            "size_bytes": shot.png.len(),
                        })
                        .to_string()
                    } else {
                        String::new()
                    };
                    Ok(noted_answer(text, &silent, json, errors))
                });
            return finish(taken, json, out, errors);
        }
        args::Asking::Detect { mut request, manifest, screen } => {
            let draft = match manifest.as_deref().map(detection::DraftFile::read).transpose() {
                Ok(draft) => draft,
                Err(trouble) => return finish(Err(trouble), json, out, errors),
            };
            if let (Some(request), Some(draft)) = (request.as_mut(), draft.as_ref()) {
                detection::ask_for_base(request, draft);
            }
            let judging = detection::Judging {
                manifest: draft.as_ref(),
                overrides: environment::zeno_home(environment)
                    .map(|home| Path::new(&home).join("agent-detection")),
                directories: harness::detection_harness_directories(environment),
            };
            let explained = match (screen, request) {
                (Some(screen), _) => detection::explain_saved(&screen, &judging, json),
                (None, Some(request)) => answered_anywhere(
                    &request,
                    named.as_deref(),
                    environment,
                    no_window,
                )
                .and_then(|(answer, silent)| {
                    let capture = detection::capture_in(&answer)?;
                    let explained =
                        detection::explain_live(&pane_named(&request), &capture, &judging, json)?;
                    Ok(noted_answer(explained, &silent, json, errors))
                }),
                (None, None) => unreachable!("a detect with no screen asks for a capture"),
            };
            return finish(explained, json, out, errors);
        }
        args::Asking::Capture { request, output } => {
            let written = answered_anywhere(&request, named.as_deref(), environment, no_window)
                .and_then(|(answer, silent)| {
                    let capture = detection::saved(&detection::capture_in(&answer)?);
                    let said = detection::write(
                        &capture,
                        &pane_named(&request),
                        output.as_deref(),
                        json,
                        out,
                    )?;
                    Ok(noted_answer(said, &silent, json, errors))
                });
            return finish(written, json, out, errors);
        }
        args::Asking::SendFrom { mut request, from } => match read_text(&from, input) {
            Ok(text) => {
                match request.payload.as_mut() {
                    Some(zeno_proto::request::Payload::SendToPane(send)) => send.text = text,
                    Some(zeno_proto::request::Payload::SplitPane(split)) => {
                        if text.trim().is_empty() {
                            let said = format!(
                                "{} holds no prompt, so there is nothing to type once the agent \
                                 is idle, and no pane was made.",
                                from.described()
                            );
                            return report(&Trouble::Refused(said), json, errors);
                        }
                        split.prompt = text;
                    }
                    _ => {}
                }
                request
            }
            Err(trouble) => return report(&trouble, json, errors),
        },
    };

    if let Some(zeno_proto::request::Payload::SplitPane(split)) = &mut request.payload
        && !split.r#type.is_empty()
        && !split.args_json.is_empty()
    {
        let asked = names_one_zeno()
            .and_then(|()| dial::environment_asked(named.as_deref(), no_window, environment));
        let read = asked.and_then(|asked| {
            pane_type::read_files(&split.r#type, &mut split.args_json, here, &asked)
        });
        if let Err(trouble) = read {
            return report(&trouble, json, errors);
        }
    }

    if workspace::verb(&request, false).is_some()
        && let Err(trouble) = names_one_zeno()
    {
        return report(&trouble, json, errors);
    }
    if (no_window || named.is_none())
        && let Some(answer) = workspace::answer(
            environment,
            &request,
            no_window,
            !no_window || windowless::can_answer(&request),
        )
    {
        return finish(
            answer.and_then(|response| answer_here(&response, json, environment)),
            json,
            out,
            errors,
        );
    }
    if no_window {
        return finish(from_the_daemon(&request, environment, json), json, out, errors);
    }

    if let Some(zeno_proto::request::Payload::UpgradeZeno(upgrade)) = &request.payload
        && upgrade.run_in_calling_pane
    {
        let answer = dial::ask_routed(&request, named.as_deref(), environment, dial::PATIENCE);
        return match answer {
            Ok((
                _,
                zeno_proto::Response {
                    payload: Some(zeno_proto::response::Payload::UpgradeCommand(plan)),
                },
            )) => match run_installer(&plan.command, environment) {
                Ok(code) => code,
                Err(trouble) => report(&trouble, json, errors),
            },
            answer => finish(
                answer.and_then(|(socket, response)| {
                    answer_from(&response, json, environment, Some(&socket))
                }),
                json,
                out,
                errors,
            ),
        };
    }

    // A question nobody narrowed, with more than one window listening. Naming no window is a
    // real problem for a write - `pane new` has to know which window it makes a pane in - and no
    // problem at all for a read, where "what is everything doing" wants all of them. Writes go
    // on refusing, and the refusal names the sockets.
    //
    // Only when several answer. One window prints exactly what it printed before this existed,
    // which is what keeps every script that reads `zeno window --json` working; none falls
    // through to `ask`, so the message about there being no window to talk to stays the one that
    // command already wrote.
    if asks_around(&request, named.as_deref(), environment) {
        let surveyed = dial::survey_around(environment, &request);
        match surveyed.nobody_answered(environment) {
            Some(Trouble::NoWindow { reason, silent }) => {
                let rendered =
                    instead_of_a_window(&request, &reason, &silent, environment, json, errors);
                return finish(rendered, json, out, errors);
            }
            Some(trouble) => return report(&trouble, json, errors),
            None => {}
        }
        let answers = held_by_one(&request, surveyed.answers);
        if answers.len() > 1 {
            let text = render::answers(&answers, json, &crate::here(environment));
            let _ = writeln!(out, "{}", text.trim_end());
            return 0;
        }
        if let Some((socket, answer)) = answers.into_iter().next() {
            return match answer
                .and_then(|response| answer_from(&response, json, environment, Some(&socket)))
            {
                Ok(text) => {
                    if !text.is_empty() {
                        let _ = writeln!(out, "{}", text.trim_end());
                    }
                    0
                }
                Err(trouble) => report(&trouble, json, errors),
            };
        }
    }

    let rendered = ask_a_window(&request, named.as_deref(), environment, json, errors);
    finish(rendered, json, out, errors)
}

fn run_installer(command: &str, environment: &BTreeMap<String, String>) -> Result<i32, Trouble> {
    use std::os::unix::process::ExitStatusExt as _;

    let status = std::process::Command::new("/bin/sh")
        .args(["-c", command])
        .env_clear()
        .envs(environment)
        .status()
        .map_err(|error| Trouble::Refused(format!("could not start the installer: {error}")))?;
    Ok(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or_default()))
}

/// Opens, reopens or closes a window, and answers what it printed under `--json`.
fn about_a_window(
    asking: args::Asking,
    socket: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
) -> Result<serde_json::Value, Trouble> {
    use wire::change::Request as Verb;
    use zeno_api::workspace_request as wire;

    let opened = match asking {
        args::Asking::ChangeWindow { name, request, window } => {
            if socket.is_some() {
                return Err(Trouble::Refused(format!(
                    "{name} asks the workstation daemon. Use ZENO_DAEMON_SOCKET to select it."
                )));
            }
            workspace::ask(environment, name, request, &window, false)
                .expect("this workspace verb requires an answer")?;
            return Ok(serde_json::json!({ "window": window }));
        }
        args::Asking::CloseWindow(name) => {
            if no_window || socket.is_none() {
                let window = name
                    .clone()
                    .or_else(|| {
                        (!no_window)
                            .then(|| dial::ask(&read_window(), socket, environment).ok())
                            .flatten()
                            .and_then(|reply| match reply.payload {
                                Some(zeno_proto::response::Payload::Window(window)) => {
                                    Some(window.name)
                                }
                                _ => None,
                            })
                    })
                    .unwrap_or_default();
                let request = Verb::WindowClose(wire::WindowTarget { window: window.clone() });
                if let Some(result) =
                    workspace::ask(environment, "window.close", request, &window, !no_window)
                {
                    let response = result?;
                    let Some(zeno_proto::response::Payload::Window(closed)) = response.payload
                    else {
                        return Err(Trouble::Unanswered(
                            "the daemon did not name the closed window".into(),
                        ));
                    };
                    return Ok(serde_json::json!({ "window": closed.name }));
                }
            }
            let closed = opening::close_a_window(environment, socket, name.as_deref())?;
            return Ok(serde_json::json!({ "window": closed }));
        }
        args::Asking::ReopenWindow(name) => {
            opening::the_closed_window(environment, socket, name.as_deref())
        }
        args::Asking::MakeWindow(onto) => {
            if no_window || socket.is_none() {
                let app = (!no_window).then(|| opening::live_socket(environment)).flatten();
                let request = Verb::WindowNew(wire::WindowNew {
                    tab: onto.tab.clone(),
                    machine: onto.daemon.clone(),
                });
                if let Some(result) =
                    workspace::ask(environment, "window.new", request, "", !no_window)
                {
                    let response = result?;
                    let Some(zeno_proto::response::Payload::Window(opened)) = response.payload
                    else {
                        return Err(Trouble::Unanswered(
                            "the daemon did not name the new window".into(),
                        ));
                    };
                    if let Some(app) = &app {
                        opening::await_daemon_window(environment, app, &opened.name)?;
                    }
                    return Ok(serde_json::json!({
                        "window": opened.name, "socket": app.unwrap_or_default()
                    }));
                }
            }
            opening::another_window(environment, socket, &onto)
        }
        _ => unreachable!("only the window verbs reach here"),
    }?;
    Ok(serde_json::json!({ "window": opened.window, "socket": opened.socket }))
}

/// The one answer among several from the app holding what the request names, when exactly one
/// holds it: a read about one pane or tab is refused by every other app, and the holder's answer
/// is the answer, as it would be with one app listening. Every answer otherwise.
fn held_by_one(
    request: &zeno_proto::Request,
    mut answers: Vec<(String, Result<zeno_proto::Response, Trouble>)>,
) -> Vec<(String, Result<zeno_proto::Response, Trouble>)> {
    if dial::named(request).is_none() {
        return answers;
    }
    let holds = |answer: &Result<zeno_proto::Response, Trouble>| {
        answer.as_ref().is_ok_and(|response| {
            !matches!(response.payload, Some(zeno_proto::response::Payload::Failure(_)))
        })
    };
    if answers.iter().filter(|(_, answer)| holds(answer)).count() == 1 {
        answers.retain(|(_, answer)| holds(answer));
    }
    answers
}

/// What is true of the machine this CLI runs on, for the window it describes.
pub(crate) fn here(environment: &BTreeMap<String, String>) -> render::Local {
    render::Local {
        daemon_socket: daemon::socket(environment).map(|socket| socket.display().to_string()),
        stale_adapter_copies: harness::stale_copies(environment),
        ..render::Local::default()
    }
}

/// [`render::answer`], with what is true of this machine for an answer that is a window, and
/// without reading its files for any other.
pub(crate) fn answer_here(
    response: &zeno_proto::Response,
    json: bool,
    environment: &BTreeMap<String, String>,
) -> Result<String, Trouble> {
    answer_from(response, json, environment, None)
}

fn answer_from(
    response: &zeno_proto::Response,
    json: bool,
    environment: &BTreeMap<String, String>,
    socket: Option<&str>,
) -> Result<String, Trouble> {
    let local = match &response.payload {
        Some(zeno_proto::response::Payload::Window(window)) if !json => {
            let mut local = here(environment);
            plugins::inspect_window(window, socket, environment, &mut local);
            local
        }
        Some(zeno_proto::response::Payload::Window(_)) => here(environment),
        Some(zeno_proto::response::Payload::Daemons(daemons)) => {
            render::Local { gone_apps: daemon::gone_apps(daemons), ..render::Local::default() }
        }
        _ => render::Local::default(),
    };
    let text = render::answer_on(response, json, &local)?;
    Ok(match &response.payload {
        Some(zeno_proto::response::Payload::Window(window)) => {
            let relay = socket
                .filter(|_| dial::far_pane(window, environment).is_some())
                .map(|socket| relay::Window::new(socket, environment));
            forward::window(text, Some(window), environment, json, relay.as_ref())
        }
        Some(zeno_proto::response::Payload::Daemons(_)) => {
            links::after_daemons(text, environment, json)
        }
        _ => text,
    })
}

/// Asks the window the caller means, or this machine's daemon when no window answers at all.
fn ask_a_window(
    request: &zeno_proto::Request,
    named: Option<&str>,
    environment: &BTreeMap<String, String>,
    json: bool,
    errors: &mut impl Write,
) -> Result<String, Trouble> {
    match dial::ask_routed(request, named, environment, dial::PATIENCE) {
        Err(Trouble::NoWindow { reason, silent }) if request.window.is_empty() => {
            instead_of_a_window(request, &reason, &silent, environment, json, errors)
        }
        asked => asked.and_then(|(socket, response)| {
            // Beside the answer rather than in it: stdout is the pane's name or the revision,
            // which a script captures. `--json` carries the note in its object instead.
            if !json && let Some(note) = canvas::note(&response) {
                say_note(note, json, errors);
            }
            answer_from(&response, json, environment, Some(&socket))
        }),
    }
}

/// This machine's daemon's answer to what no window answered, or why there is none. A window that
/// was there and silent is named once the daemon has answered, so a caller knows whose answer it
/// is reading: on stderr, or in `--json` as the answer's `note`.
fn instead_of_a_window(
    request: &zeno_proto::Request,
    reason: &str,
    silent: &[String],
    environment: &BTreeMap<String, String>,
    json: bool,
    errors: &mut impl Write,
) -> Result<String, Trouble> {
    let answered = after_window_missed(request, reason, silent, environment)
        .and_then(|answer| render_daemon(answer, environment, json))?;
    Ok(noted_answer(answered, silent, json, errors))
}

fn after_window_missed(
    request: &zeno_proto::Request,
    reason: &str,
    silent: &[String],
    environment: &BTreeMap<String, String>,
) -> Result<windowless::Answered, Trouble> {
    if !silent.is_empty()
        && let Some((name, _)) = workspace::verb(request, true)
    {
        return Err(Trouble::Unanswered(format!(
            "a window accepted the connection for {name} and did not answer. The request may have taken effect"
        )));
    }
    if let Some(answer) =
        workspace::answer(environment, request, true, windowless::can_answer(request))
    {
        return answer.map(|response| windowless::Answered::Response(Box::new(response)));
    }
    if let Some(needed) = windowless::canvas_needs_window(request) {
        return Err(Trouble::Refused(format!("{needed}, and {reason}")));
    }
    if !windowless::can_answer(request) {
        return Err(Trouble::Unreachable(format!("{reason} {WITHOUT_A_WINDOW}")));
    }
    windowless::ask(request, environment).map_err(|trouble| neither(reason, trouble))
}

/// The answer to `request` from the window it names, or with no window answering, from this
/// machine's daemon; with the windows that took the request and never answered.
fn answered_anywhere(
    request: &zeno_proto::Request,
    named: Option<&str>,
    environment: &BTreeMap<String, String>,
    no_window: bool,
) -> Result<(Box<zeno_proto::Response>, Vec<String>), Trouble> {
    let (answer, silent) = if no_window {
        (windowless::ask(request, environment)?, Vec::new())
    } else {
        match dial::ask(request, named, environment) {
            Ok(answer) => return Ok((Box::new(answer), Vec::new())),
            Err(Trouble::NoWindow { reason, silent }) if request.window.is_empty() => {
                (after_window_missed(request, &reason, &silent, environment)?, silent)
            }
            Err(trouble) => return Err(trouble),
        }
    };
    let windowless::Answered::Response(answer) = answer else {
        return Err(Trouble::Refused(
            "this machine's daemon answered with no response; this is likely a bug in Zeno".into(),
        ));
    };
    Ok((answer, silent))
}

/// The pane a capture asked for, as it was named, or the one the window's keyboard is on.
fn pane_named(request: &zeno_proto::Request) -> String {
    match &request.payload {
        Some(zeno_proto::request::Payload::CapturePane(capture)) if !capture.pane_id.is_empty() => {
            capture.pane_id.clone()
        }
        _ => "the focused pane".to_string(),
    }
}

fn noted_answer(
    answered: String,
    silent: &[String],
    json: bool,
    errors: &mut impl Write,
) -> String {
    if silent.is_empty() {
        return answered;
    }
    let notes: Vec<String> = silent.iter().map(|path| dial::passed_over(path)).collect();
    if json && let Some(noted) = with_note(&answered, &notes.join(" ")) {
        return noted;
    }
    for note in &notes {
        say_note(note, json, errors);
    }
    answered
}

/// A JSON answer with `note` added, or nothing when the answer is not one JSON object. In the
/// answer rather than beside it on stderr, because an agent reads the two streams merged and a
/// second document breaks a parser expecting one.
fn with_note(answer: &str, note: &str) -> Option<String> {
    let mut document: serde_json::Value = serde_json::from_str(answer).ok()?;
    document.as_object_mut()?.insert("note".to_string(), note.into());
    Some(document.to_string())
}

/// Whether a window's refusal is one this machine's daemon may answer in place of: no window
/// answered at all, and the caller named none by `--window`. Anything else - several answering,
/// one named and missing, a socket this process may not open - is the caller's to settle.
pub(crate) fn instead_of(trouble: &Trouble, request: &zeno_proto::Request) -> bool {
    matches!(trouble, Trouble::NoWindow { .. }) && request.window.is_empty()
}

/// Why a request found no window, and then no daemon either: both, since the first is what a
/// caller can usually act on.
pub(crate) fn neither(window: &str, daemon: Trouble) -> Trouble {
    match daemon {
        Trouble::Unreachable(daemon) => Trouble::Unreachable(format!(
            "{window} This machine's zeno-daemon could have answered instead, and did not \
             either: {daemon}"
        )),
        other => other,
    }
}

/// What a refusal for want of a window adds, so a caller learns what still works.
const WITHOUT_A_WINDOW: &str = "Without one, `zeno window`, `zeno daemons`, the canvas commands other than \
    `screenshot` and `scroll`, and the pane verbs that make, name, read, type into, wait on, compact, clear, restart, mark unread, hide, \
    show, quiet and close panes on this machine still work, answered by its zeno-daemon or the \
    records beside it; the rest is about what only a window holds: its tabs, its keyboard and what \
    it has on screen.";

/// Asks this machine's daemon what a window was asked, and renders what it says the way a
/// window's answer is rendered.
fn from_the_daemon(
    request: &zeno_proto::Request,
    environment: &BTreeMap<String, String>,
    json: bool,
) -> Result<String, Trouble> {
    if let Some(reason) = windowless::canvas_needs_window(request) {
        return Err(Trouble::Refused(reason.into()));
    }
    if !windowless::can_answer(request) {
        return Err(Trouble::Refused(format!(
            "--no-window asks this machine's zeno-daemon, and this needs a window. \
             {WITHOUT_A_WINDOW}"
        )));
    }
    render_daemon(windowless::ask(request, environment)?, environment, json)
}

fn render_daemon(
    answer: windowless::Answered,
    environment: &BTreeMap<String, String>,
    json: bool,
) -> Result<String, Trouble> {
    match answer {
        windowless::Answered::Response(response) => answer_here(&response, json, environment),
        windowless::Answered::Window { window, socket } => {
            let text = render::daemon_window(&window, &socket, json, &here(environment));
            Ok(forward::window(text, None, environment, json, None))
        }
    }
}

/// A watch's answers, and where they come from.
struct Followed {
    answers: Box<dyn Answers>,
    /// Whether this machine's daemon is answering, in place of a window or by `--no-window`.
    by_the_daemon: bool,
    /// The windows passed over for not answering, which the daemon is answering instead of.
    passed_over: Vec<String>,
}

/// Where a watch's answers come from: the window, or this machine's daemon when none answers
/// or the caller said `--no-window`.
fn follow(
    request: &zeno_proto::Request,
    named: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
) -> Result<Followed, Trouble> {
    let from_the_daemon = |passed_over: Vec<String>| {
        windowless::follow(request, environment).map(|watching| Followed {
            answers: Box::new(watching),
            by_the_daemon: true,
            passed_over,
        })
    };
    if no_window {
        return from_the_daemon(Vec::new());
    }
    match dial::follow(request, named, environment) {
        Err(Trouble::NoWindow { reason, silent }) if request.window.is_empty() => {
            from_the_daemon(silent).map_err(|trouble| neither(&reason, trouble))
        }
        followed => followed.map(|answers| Followed {
            answers: Box::new(answers),
            by_the_daemon: false,
            passed_over: Vec::new(),
        }),
    }
}

/// A watch's answers, once the windows the daemon is answering for have been named on stderr.
fn say_passed_over(followed: Followed, json: bool, errors: &mut impl Write) -> Box<dyn Answers> {
    for path in &followed.passed_over {
        say_note(&dial::passed_over(path), json, errors);
    }
    followed.answers
}

/// What a wait on context says before it begins, about each pane it names whose agent has not
/// said how full its context is: such a wait can still be met, once the agent says, and a caller
/// whose harness never will should hear that now rather than after its timeout.
///
/// Read from the window, or the daemon in its place, the way `zeno window` would be. Advice
/// rather than a check, so a read that fails says nothing and leaves the wait to say what is
/// wrong.
fn context_unsaid(
    request: &zeno_proto::Request,
    named: Option<&str>,
    no_window: bool,
    environment: &BTreeMap<String, String>,
) -> Vec<String> {
    let Some(zeno_proto::request::Payload::WatchPanes(watch)) = request.payload.as_ref() else {
        return Vec::new();
    };
    if watch.context_at_least.is_none() {
        return Vec::new();
    }
    let mut read = zeno_proto::Request::new(zeno_proto::request::Payload::ReadWindow(
        zeno_proto::ReadWindow::default(),
    ));
    read.window.clone_from(&request.window);
    let window = if no_window {
        windowless::ask(&read, environment).ok()
    } else {
        match dial::ask(&read, named, environment) {
            Ok(response) => Some(windowless::Answered::Response(Box::new(response))),
            Err(trouble) if instead_of(&trouble, &read) => windowless::ask(&read, environment).ok(),
            Err(_) => None,
        }
    };
    let window = match window {
        Some(windowless::Answered::Window { window, .. }) => *window,
        Some(windowless::Answered::Response(response)) => match response.payload {
            Some(zeno_proto::response::Payload::Window(window)) => window,
            _ => return Vec::new(),
        },
        None => return Vec::new(),
    };
    let candidates = dial::panes_held(&window);
    watch
        .pane_ids
        .iter()
        .filter_map(|typed| {
            let id = match zeno_core::pane_address::resolve(typed, &candidates) {
                zeno_core::pane_address::Address::Pane(id) => id,
                _ => typed.clone(),
            };
            window.panes.iter().find(|pane| {
                pane.pane_id == id
                    && pane.facts.as_ref().is_none_or(|facts| facts.context_used.is_none())
            })
        })
        .map(|pane| {
            let pane_id = &pane.pane_id;
            if pane.adapter == "silent" {
                format!(
                    "{pane_id}'s adapter is not reporting, so it will not say how full its \
                     context is and --context cannot end this wait. The adapter is not \
                     installed or not running: `zeno harness install`, on the machine the \
                     agent runs on, installs it, Codex runs one only once it is trusted in \
                     /hooks, and a session takes one up when restarted (`zeno docs harnesses`)."
                )
            } else {
                format!(
                    "{pane_id} has not said how full its context is. {} say it once \
                     Zeno's adapter is installed (`zeno docs harnesses`); until {pane_id} \
                     does, --context cannot end this wait.",
                    harness::display_names(environment)
                )
            }
        })
        .collect()
}

/// Something worth knowing that is not an answer, on stderr so a script reading the answers
/// does not read it.
pub(crate) fn say_note(note: &str, json: bool, errors: &mut impl Write) {
    if json {
        let _ = writeln!(errors, "{}", serde_json::json!({ "note": note }));
    } else {
        let _ = writeln!(errors, "zeno: {note}");
    }
}

/// A stream of answers to a watch, from a window or from this machine's daemon.
///
/// `Send` so a layout being drawn again can read it on a thread of its own.
trait Answers: Send {
    fn next(
        &mut self,
        deadline: Option<std::time::Instant>,
    ) -> Result<zeno_proto::Response, dial::Ended>;
}

impl Answers for dial::Answers {
    fn next(
        &mut self,
        deadline: Option<std::time::Instant>,
    ) -> Result<zeno_proto::Response, dial::Ended> {
        dial::Answers::next(self, deadline)
    }
}

impl Answers for windowless::Watching {
    fn next(
        &mut self,
        deadline: Option<std::time::Instant>,
    ) -> Result<zeno_proto::Response, dial::Ended> {
        windowless::Watching::next(self, deadline)
    }
}

/// Prints an answer, or reports why there is none, and says what to exit with.
fn finish(
    rendered: Result<String, Trouble>,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    match rendered {
        Ok(text) => {
            if !text.is_empty() {
                let _ = writeln!(out, "{}", text.trim_end());
            }
            0
        }
        Err(Trouble::Unheard(text)) => {
            let _ = writeln!(out, "{}", text.trim_end());
            6
        }
        Err(trouble) => report(&trouble, json, errors),
    }
}

/// Prints a watch's answers as they arrive, and exits with how it ended.
///
/// Each line is flushed as it is written, because the reader is usually a pipe - a Monitor, a
/// `while read` loop - that is acting on each line as it comes, and a line sitting in a buffer
/// is a change nobody hears about.
fn watch(
    request: &zeno_proto::Request,
    timeout: Option<std::time::Duration>,
    answers: Result<Box<dyn Answers>, Trouble>,
    json: bool,
    out: &mut impl Write,
    errors: &mut impl Write,
) -> i32 {
    let deadline = timeout.map(|timeout| std::time::Instant::now() + timeout);
    let on_context = matches!(
        request.payload.as_ref(),
        Some(zeno_proto::request::Payload::WatchPanes(watch)) if watch.context_at_least.is_some()
    );
    let mut answers = match answers {
        Ok(answers) => answers,
        Err(trouble) => return report(&trouble, json, errors),
    };
    loop {
        let response = match answers.next(deadline) {
            Ok(response) => response,
            Err(dial::Ended::HungUp(detail)) => {
                return report(&Trouble::Unreachable(detail), json, errors);
            }
            Err(dial::Ended::TimedOut) => {
                let waited = timeout.map_or(0, |timeout| timeout.as_secs());
                return report(&Trouble::TimedOut(ran_out(request, waited)), json, errors);
            }
        };
        if matches!(response.payload, Some(zeno_proto::response::Payload::Ok(_))) {
            return 0;
        }
        match render::answer(&response, json) {
            Ok(line) => {
                let line = if on_context { with_context(line, &response, json) } else { line };
                // The reader went away - `| head -1`, a Monitor stopped. Nothing is wrong, and
                // there is nobody left to say anything to.
                if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() {
                    return 0;
                }
            }
            Err(trouble) => return report(&trouble, json, errors),
        }
    }
}

/// A pane that met a wait on context, with the context it said: the state alone would not say
/// why a wait for a full context ended on an agent still working.
fn with_context(line: String, response: &zeno_proto::Response, json: bool) -> String {
    let Some(zeno_proto::response::Payload::PaneState(agent)) = response.payload.as_ref() else {
        return line;
    };
    let Some(used) = agent.facts.as_ref().and_then(|facts| facts.context_used) else {
        return line;
    };
    if !json {
        return format!("{line}  {used:.0}% context");
    }
    match serde_json::from_str::<serde_json::Value>(&line) {
        Ok(mut value) => {
            value["context_used"] = used.into();
            value.to_string()
        }
        Err(_) => line,
    }
}

/// What a wait that ran out says, naming what it was waiting for.
fn ran_out(request: &zeno_proto::Request, waited: u64) -> String {
    let Some(zeno_proto::request::Payload::WatchPanes(watch)) = request.payload.as_ref() else {
        return format!("nothing arrived within {waited}s.");
    };
    let until = zeno_core::Until::parse(&watch.until, watch.context_at_least)
        .map_or_else(|_| watch.until.join(" or "), |until| until.spelled());
    format!(
        "{} {} not {until} within {waited}s. Waiting changed nothing, so waiting again is \
         harmless; `zeno window` says what {} doing now.",
        watch.pane_ids.join(", "),
        if watch.pane_ids.len() == 1 { "was" } else { "were" },
        if watch.pane_ids.len() == 1 { "it is" } else { "they are" },
    )
}

/// The text a `pane send --file` or `pane send -` types, read before anything is dialed.
///
/// A failure here is a refusal: nothing has been asked of a window yet, so there is nothing
/// that could have happened.
fn read_text(from: &args::TextSource, input: &mut impl Read) -> Result<String, Trouble> {
    let bytes = match from {
        args::TextSource::File(path) => std::fs::read(path).map_err(|error| {
            Trouble::Refused(format!("could not read {path} ({error}), so nothing was sent."))
        })?,
        args::TextSource::Stdin => {
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes).map_err(|error| {
                Trouble::Refused(format!(
                    "could not read the text from stdin ({error}), so nothing was sent."
                ))
            })?;
            bytes
        }
    };
    args::text_of(bytes, from).map_err(Trouble::Refused)
}

/// Refusals go to stderr, in whichever shape was asked for.
///
/// stderr rather than stdout even under `--json`, so that a caller reading stdout gets the answer
/// or nothing - a script that piped an error object into `jq` and got a field it did not expect is
/// worse off than one that got nothing and a non-zero exit.
fn report(trouble: &Trouble, json: bool, errors: &mut impl Write) -> i32 {
    if json {
        let mut error = serde_json::json!({ "error": trouble.detail() });
        if let Trouble::MayHaveMade { pane, .. } = trouble {
            error["pane"] = pane.clone().into();
        }
        let _ = writeln!(errors, "{error}");
    } else {
        let _ = writeln!(
            errors,
            "{}zeno{}: {}",
            render::ERROR.render(),
            render::ERROR.render_reset(),
            trouble.detail()
        );
    }
    trouble.code()
}

/// Whether this command may be asked of every window rather than of one.
///
/// Two conditions, and both are about what the caller said rather than about how many windows
/// there are. It has to be a question, which `zeno_proto::only_reads` decides and the window
/// itself reads for a different purpose. And the caller has to have named no window: `--socket`
/// and `$ZENO_SOCKET` each mean one, and the second is set in every pane Zeno makes - so a
/// command run where somebody is working already knows which window it is about. So this
/// reaches a caller standing outside every pane, and one in a pane whose window has quit, which
/// asks the windows open beside it (`dial::around`).
fn asks_around(
    request: &zeno_proto::Request,
    named: Option<&str>,
    environment: &BTreeMap<String, String>,
) -> bool {
    let in_a_pane =
        environment.get(environment::WINDOW_SOCKET).is_some_and(|path| !path.is_empty());
    if named.is_some()
        || !request.window.is_empty()
        || (in_a_pane && !dial::own_window_gone(environment))
    {
        return false;
    }
    request.payload.as_ref().is_some_and(|payload| {
        !matches!(
            payload,
            zeno_proto::request::Payload::ReadCanvas(_)
                | zeno_proto::request::Payload::ScreenshotCanvas(_)
                | zeno_proto::request::Payload::ScreenshotWindow(_)
        ) && zeno_proto::only_reads(payload)
    })
}

/// The request that asks a window what it is showing.
///
/// Built here as well as in `args` because two commands that name no window still have to ask
/// one something: listing windows asks every window this, and making one asks a window that has
/// only just appeared whether it is ready to be handed to a caller.
pub(crate) fn read_window() -> zeno_proto::Request {
    zeno_proto::Request::new(zeno_proto::request::Payload::ReadWindow(
        zeno_proto::ReadWindow::default(),
    ))
}
