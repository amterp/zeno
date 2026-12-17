//! `zeno-daemon report`: what the agent in a pane says about itself, told to the daemon that
//! owns the pane.
//!
//! Run from inside a pane - by a harness's hooks and statusline - it finds its pane and its
//! daemon in the environment the daemon gave the pane (`ZENO_PANE`, `ZENO_DAEMON_SOCKET`),
//! so it needs no window and works on a machine where the daemon is the only piece of Zeno
//! installed. It is quick and quiet: one request, a short timeout, and nothing printed unless
//! the daemon did not take the report, or `--read-messages` read a message to print.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use zeno_daemon_proto::msg_request::read::Hook;
use zeno_daemon_proto::reading::{self, Shown};
use zeno_daemon_proto::{self as proto, ConnectionKind, connection, msg_request, pane_request};

use crate::session::HANDING_OVER;

/// The most JSON `--from` reads from stdin. A statusline's or a hook's input is a few kilobytes.
const STDIN_BYTES: u64 = 1 << 20;

/// Recent title records are read by the reporting process so file I/O stays off the daemon lock.
const CLAUDE_TRANSCRIPT_TAIL_BYTES: u64 = 64 << 10;
const CLAUDE_TITLE_FILE_BYTES: u64 = 4 << 10;
pub(crate) const CLAUDE_CUSTOM_TITLE: &str = "claude_custom_title";

/// The most JSON `--unless` alone reads from stdin, where it fills nothing into the report. A
/// tool-call hook's input carries the tool's whole input and result, which a large file read or
/// written takes to megabytes; past this, the hook reports nothing for that call.
const UNLESS_STDIN_BYTES: u64 = 16 << 20;

/// The flags `--from` may fill: each one that takes one value.
const FROM_FLAGS: [&str; 18] = [
    "context-used",
    "context-tokens",
    "context-window-tokens",
    "context-session",
    "model",
    "effort",
    "cost-usd",
    "waiting",
    "session-name",
    "session-id",
    "session-transcript",
    "session-directory",
    "context-change-id",
    "agent",
    "state",
    "submitted-prompt",
    "submitted-prompt-id",
    "accepted-prompt-id",
];

/// The integer flags `--from-sum` may fill by summing non-negative integer JSON pointers.
const FROM_SUM_FLAGS: [&str; 1] = ["context-tokens"];

/// How long a report waits for its daemon, from dialing to the answer. A hook that runs on every
/// sub-agent and a statusline that runs on every message must not hold their harness up.
const PATIENCE: Duration = Duration::from_secs(2);

/// How long a report saying what the agent waits on waits for its daemon. An agent runs it once,
/// as it ends its turn, so nothing is held up by a longer wait, and a wait it believed declared
/// and was not leaves it asleep with nothing to wake it.
const WAITING_PATIENCE: Duration = Duration::from_secs(10);

/// How long a report that ran out of patience while printing the messages it read waits for the
/// print, and for the daemon to count them read, to finish.
const PRINT_PATIENCE: Duration = Duration::from_secs(2);

/// How long the daemon holds a hook's in-flight held-read lease before treating it as abandoned.
/// `report` waits at most [`WAITING_PATIENCE`] for a read and acknowledges right after printing.
pub(crate) const HOOK_READ_LEASE: Duration = WAITING_PATIENCE;

/// Why a report was not confirmed, by what its sender should do next.
#[derive(Debug)]
enum Unreported {
    /// Nothing reached the daemon, or it refused the report: reporting again is safe.
    NotReported(String),
    /// The daemon took the report and the answer never came, so it may have landed.
    AnswerLost(String),
}

const USAGE: &str = "usage: zeno-daemon report [--pane PANE] [--token TOKEN] [--context-used PERCENT] \
    [--context-tokens COUNT] [--context-window-tokens COUNT] \
    [--context-session ID] [--model NAME] [--effort LEVEL] [--cost-usd DOLLARS] [--subagent-started | --subagent-stopped] \
    [--fact KEY=VALUE]... [--waiting TEXT [--until-exits PID | --until-message-from SENDER[,SENDER...]...] [--until-time DURATION]] [--clear] \
    [--agent NAME [--state working|blocked|idle] [--session-name NAME] \
    [--session-id ID [--session-transcript PATH --session-directory DIRECTORY]] \
    [--compacting] [--context-cleared | --context-compacted | --session-started \
    [--context-change-id ID]] [--submitted-prompt TEXT --submitted-prompt-id ID] \
    [--accepted-prompt-id ID]] \
    [--from FLAG=POINTER]... [--from-sum FLAG=POINTER,POINTER,...]... [--unless POINTER]... [--read-messages at-work|all [--print-as text|context:EVENT]]\n\n\
    Tells the daemon that owns this pane what the agent in it says about itself. The pane is \
    $ZENO_PANE unless --pane names another, by its id, callsign or name, and the daemon is the one at \
    $ZENO_DAEMON_SOCKET. --effort is the reasoning effort the model runs at, as the harness \
    names it (high). --context-used is how full the context is as a percent of the model's whole \
    context window, never of a smaller window the harness compacts at by itself; \
    --context-tokens is how many tokens the context holds, and --context-window-tokens how many \
    the whole window holds. A report giving both counts and no --context-used gets the percent \
    from them, which is how an adapter that knows both should report. An empty model, effort \
    or fact value removes it; --clear forgets everything \
    reported before, and applies first. --context-session is the harness's id for the session \
    the context and cost belong to: a report naming another session than the last forgets the \
    context and cost reported before it, as a statusline naming a new session after /clear \
    does. It does not name the pane's session, as --session-id does. --waiting says what the agent ended its turn to wait \
    on, work it started itself; it lasts until a later turn ends without saying it again, and \
    an empty one clears it. Say it in each turn that ends to wait. A prompt Zeno gives the \
    agent, a message's wake or a compaction, does not end it, and a wait nothing is known to \
    end lasts 10 minutes at most. --until-exits ends the wait when process \
    PID exits instead, and the daemon then tells the agent in a message, which wakes it: for a \
    harness nothing else wakes when its work ends. Turns do not end such a wait. \
    --until-message-from ends the wait when a message from SENDER is delivered; unrelated \
    senders leave it standing. It takes several senders, separated by commas or by giving it \
    again, and a message from any one of them ends the wait; a sender whose pane closes leaves \
    the wait, which ends once none is left. SENDER is read as `zeno msg post --to` reads it: \
    a pane id, callsign or unique name, including on a linked machine, or @human for the \
    person. It cannot be combined with --until-exits. --until-time puts a deadline on the wait, \
    as a whole number and a unit (30s, 45m, 2h, 1d): if the agent still holds the wait when that \
    long has passed, the daemon ends it and tells the agent in a message, which wakes it, so \
    work that hangs does not leave the agent waiting for good. It goes with either of the \
    other two or with neither, and a wait given one has no 10 minute limit. --state is the \
    agent's own word on what it is doing, which outranks what detection reads off its screen while fresh; --agent names the agent, \
    as its detection manifest does (claude), and the state counts only while that agent is \
    the pane's. --session-name is what the agent's harness calls its session, empty for no \
    name: the pane takes a name the session is given once it has started, and gives the \
    session the pane's own name otherwise. It needs --agent, as --state does. --session-id is \
    the harness's id for its session, which the daemon names it by to reach it through the \
    harness's own command, where its manifest says how; empty forgets it. It needs --agent too. \
    --session-transcript and --session-directory attach absolute paths from the same hook as \
    a nonempty --session-id. A daemon before protocol 1.19 receives the session id alone. \
    --compacting says the agent's harness began compacting its context by itself, so the turn it \
    shows as is not the agent going to work; it needs --agent too. --context-cleared says the \
    agent's context was cleared, and --context-compacted that it was compacted. \
    --session-started says a session started, which counts as a clear only when the agent still \
    held another session, as --session-id in the same report settles. A report says at most one \
    of the three, and needs --agent. --context-change-id is the harness's own id for that \
    change, by which the daemon takes one change once however many hooks report it. A harness's \
    hooks translate what their harness hands them into these flags: Zeno reads no harness's \
    hook payload. --submitted-prompt is a prompt submitted to the agent's harness, as its prompt \
    hook is handed it, and --submitted-prompt-id the harness's id for it, which it needs. \
    --accepted-prompt-id is the id of a prompt the harness has since acted on, as a hook later in \
    that prompt's turn is handed it. A wake typed carrying a message's text counts that message \
    read only once the prompt holding it is reported submitted and then accepted, since another \
    prompt hook may block a prompt after it was submitted; only a pane whose harness has reported \
    an accepted prompt is sent such wakes. Each needs --agent. \
    --from fills a flag from the JSON object on stdin, which a harness hands its hooks and \
    statusline: --from context-used=/context_window/used_percentage reads that JSON pointer, a \
    number or text, as --context-used's value. --from-sum FLAG=POINTER,POINTER,... sums non-negative \
    integer pointers (for --context-tokens), treating missing or null terms as zero and omitting the \
    flag when the sum is zero. A value missing or null leaves a --from flag out, and \
    a flag given later replaces one given before, so --session-name '' before a --from \
    session-name says no name when the JSON has none, and --from session-id=/session_id reads \
    the id a hook is handed. Stdin is read only for --from, --from-sum and --unless, and never \
    from a terminal. A report with no values from stdin or flags is not sent. --unless POINTER \
    sends nothing at all when the JSON on stdin holds a value other than null at POINTER: \
    --unless /agent_id leaves out a hook's event that names a sub-agent at the top level, and \
    never one whose tool input merely holds that text. --read-messages then reads the agent's \
    messages on the same connection and prints them on stdout as `zeno msg read` does, or \
    prints nothing when there are none; it needs --agent, and makes no session take part in a \
    group. --print-as says how: text, as above, or context:EVENT, the JSON a Codex or Claude \
    Code hook prints to add them to the model's context, {\"hookSpecificOutput\": \
    {\"hookEventName\": EVENT, \"additionalContext\": TEXT}}, which the report prints itself so \
    that no other program stands between the print and the harness. at-work reads only what was posted to reach the agent at work, for a hook at a tool \
    call, and all reads everything that rings it, for a hook at a turn's start. While a pane's \
    hooks read at its tool calls, the daemon types nothing into it as its agent works. The \
    daemon has \
    2 seconds to answer, or 10 with --waiting. Exit 1 says nothing was reported and reporting \
    again is safe; exit 4 says the daemon took the report and did not answer, so it may have \
    landed: read `zeno window` before reporting again.";

pub(crate) fn run(arguments: impl Iterator<Item = String>) -> ExitCode {
    let Filled { arguments, came_up_empty, skipped } =
        match filled_from(arguments.collect(), read_stdin) {
            Ok(filled) => filled,
            Err(problem) => {
                eprintln!("zeno-daemon report: {problem}\n{USAGE}");
                return ExitCode::from(2);
            }
        };
    // The hook's event is one this hook does not report, such as a sub-agent's tool call.
    if skipped {
        return ExitCode::SUCCESS;
    }
    let (report, reading) = match parse(arguments.into_iter(), |name| std::env::var(name).ok()) {
        Ok(Parsed::Report { report, reading }) => (*report, reading),
        Ok(Parsed::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(problem) => {
            eprintln!("zeno-daemon report: {problem}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    // A hook whose input held none of what it reads from it - a session start that carried no id
    // - has nothing to tell, and the daemon is not dialed for it. An explicitly present empty
    // token is never silently ignored as a no-op.
    if came_up_empty && says_nothing(&report) && report.token.as_deref() != Some("") {
        return ExitCode::SUCCESS;
    }
    let Some(socket) = std::env::var_os("ZENO_DAEMON_SOCKET").map(PathBuf::from) else {
        eprintln!(
            "zeno-daemon report: ZENO_DAEMON_SOCKET is not set, so this is not running in a \
             pane of a Zeno daemon and there is nobody to tell"
        );
        return ExitCode::FAILURE;
    };
    let patience = if report.waiting.is_some() { WAITING_PATIENCE } else { PATIENCE };
    match send_within(socket, report, reading, patience) {
        Ok(Ok(())) => ExitCode::SUCCESS,
        // The report landed, which is what the exit status says.
        Ok(Err(problem)) => {
            eprintln!("zeno-daemon report: the report landed, and {problem}");
            ExitCode::SUCCESS
        }
        Err(Unreported::NotReported(problem)) => {
            eprintln!("zeno-daemon report: {problem}");
            ExitCode::FAILURE
        }
        // Exit 4 as `zeno` uses it: the request may have happened, so do not repeat it blind.
        Err(Unreported::AnswerLost(problem)) => {
            eprintln!(
                "zeno-daemon report: {problem}, so the report may have landed. Read `zeno \
                 window` before reporting again: a repeated --subagent-started or \
                 --subagent-stopped counts twice."
            );
            ExitCode::from(4)
        }
    }
}

/// The arguments with each `--from FLAG=POINTER` replaced by `--FLAG VALUE`, the value read out of
/// the JSON object `stdin` gives - read once, and only when a `--from` or `--unless` asks for it -
/// or by nothing where the JSON holds no value there. Kept in place, so that order decides
/// between a `--from` and the same flag given outright. An `--unless POINTER` whose pointer holds
/// a value skips the whole report.
fn filled_from(
    arguments: Vec<String>,
    stdin: impl FnOnce(u64) -> Result<String, String>,
) -> Result<Filled, String> {
    let fills = arguments.iter().any(|argument| argument == "--from" || argument == "--from-sum");
    if !fills && !arguments.iter().any(|argument| argument == "--unless") {
        return Ok(Filled { arguments, came_up_empty: false, skipped: false });
    }
    let limit = if fills { STDIN_BYTES } else { UNLESS_STDIN_BYTES };
    let json: serde_json::Value = serde_json::from_str(&stdin(limit)?).map_err(|error| {
        format!("--from and --unless read a JSON object on stdin, and it is not one: {error}")
    })?;
    let mut filled = Vec::with_capacity(arguments.len());
    let mut found = false;
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        if argument == "--unless" {
            let pointer = arguments.next().ok_or("--unless needs a JSON pointer")?;
            if !pointer.starts_with('/') {
                return Err(format!("--unless {pointer} is not a JSON pointer, such as /agent_id"));
            }
            if json.pointer(&pointer).is_some_and(|value| !value.is_null()) {
                return Ok(Filled { arguments: Vec::new(), came_up_empty: false, skipped: true });
            }
            continue;
        }
        if argument == "--from-sum" {
            let given = arguments.next().ok_or("--from-sum needs a value")?;
            let (flag, pointers) = given
                .split_once('=')
                .ok_or(format!("--from-sum {given} is not FLAG=POINTER,..."))?;
            if !FROM_SUM_FLAGS.contains(&flag) {
                return Err(format!(
                    "--from-sum {given} names {flag}, and --from-sum fills only {}",
                    FROM_SUM_FLAGS.join(", ")
                ));
            }
            let mut sum: u64 = 0;
            for pointer in pointers.split(',') {
                if pointer.is_empty() {
                    return Err(format!("--from-sum {given} has an empty JSON pointer"));
                }
                match json.pointer(pointer) {
                    None | Some(serde_json::Value::Null) => {}
                    Some(serde_json::Value::Number(number)) => {
                        let count = number.as_u64().ok_or_else(|| {
                            format!(
                                "--from-sum {given} found {number} at {pointer}, which is not a \
                                 non-negative integer"
                            )
                        })?;
                        sum = sum.saturating_add(count);
                    }
                    Some(other) => {
                        return Err(format!(
                            "--from-sum {given} found {other} at {pointer}, which is not a \
                             non-negative integer"
                        ));
                    }
                }
            }
            if sum > 0 {
                filled.extend([format!("--{flag}"), sum.to_string()]);
                found = true;
            }
            continue;
        }
        if argument != "--from" {
            filled.push(argument);
            continue;
        }
        let given = arguments.next().ok_or("--from needs a value")?;
        let (flag, pointer) =
            given.split_once('=').ok_or(format!("--from {given} is not FLAG=POINTER"))?;
        if !FROM_FLAGS.contains(&flag) {
            return Err(format!(
                "--from {given} names {flag}, and --from fills only {}",
                FROM_FLAGS.join(", ")
            ));
        }
        let value = match json.pointer(pointer) {
            None | Some(serde_json::Value::Null) => continue,
            Some(serde_json::Value::String(text)) => text.clone(),
            Some(serde_json::Value::Number(number)) => number.to_string(),
            Some(other) => {
                return Err(format!("--from {given} found {other}, which is not text or a number"));
            }
        };
        filled.extend([format!("--{flag}"), value]);
        found = true;
    }
    Ok(Filled { arguments: filled, came_up_empty: fills && !found, skipped: false })
}

/// The arguments with every `--from` filled in, whether there were some and every one of them
/// found nothing, and whether an `--unless` found its value, which says to report nothing.
struct Filled {
    arguments: Vec<String>,
    came_up_empty: bool,
    skipped: bool,
}

/// Whether a report holds nothing beyond its pane, agent, and delegation token.
fn says_nothing(report: &pane_request::Report) -> bool {
    *report
        == pane_request::Report {
            pane: report.pane.clone(),
            harness: report.harness.clone(),
            token: report.token.clone(),
            ..pane_request::Report::default()
        }
}

/// A harness's JSON, from standard input. Refused at a terminal, where nothing would arrive and the
/// read would wait on a person.
fn read_stdin(limit: u64) -> Result<String, String> {
    use std::io::IsTerminal as _;
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        return Err(
            "--from and --unless read a JSON object on stdin, and none is piped in".to_string()
        );
    }
    let mut text = String::new();
    stdin
        .lock()
        .take(limit + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("could not read the JSON on stdin: {error}"))?;
    if text.len() as u64 > limit {
        return Err(format!("read at most {limit} bytes of JSON on stdin, and more came"));
    }
    Ok(text)
}

enum Parsed {
    Report { report: Box<pane_request::Report>, reading: Option<Reading> },
    Help,
}

/// What `--read-messages` reads after the report, and how `--print-as` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reading {
    hook: Hook,
    print_as: PrintAs,
}

/// How the messages a report read are printed for the hook that ran it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum PrintAs {
    /// As `zeno msg read` prints them.
    #[default]
    Text,
    /// As a hook's added context: `hookSpecificOutput.additionalContext` for the event named.
    Context(String),
}

impl PrintAs {
    fn parse(given: &str) -> Result<PrintAs, String> {
        match given {
            "text" => Ok(PrintAs::Text),
            _ => match given.strip_prefix("context:") {
                Some(event) if !event.is_empty() => Ok(PrintAs::Context(event.to_string())),
                _ => Err(format!(
                    "--print-as {given} is not text or context:EVENT, such as context:PostToolUse"
                )),
            },
        }
    }

    /// `text` as this prints it, without the newline that ends it.
    fn render(&self, text: &str) -> String {
        match self {
            PrintAs::Text => text.to_string(),
            PrintAs::Context(event) => serde_json::json!({
                "hookSpecificOutput": { "hookEventName": event, "additionalContext": text }
            })
            .to_string(),
        }
    }
}

fn parse(
    mut arguments: impl Iterator<Item = String>,
    environment: impl Fn(&str) -> Option<String>,
) -> Result<Parsed, String> {
    let mut report = pane_request::Report::default();
    let mut pane = None;
    let mut token = None;
    let mut facts = HashMap::new();
    let mut transcript_path = None;
    let mut session_directory = None;
    let mut read_messages = None;
    let mut print_as = None;
    while let Some(argument) = arguments.next() {
        let mut value = |flag: &str| arguments.next().ok_or(format!("{flag} needs a value"));
        match argument.as_str() {
            "--pane" => pane = Some(value("--pane")?),
            "--token" => token = Some(parse_token(&value("--token")?)?),
            "--context-used" => {
                let given = value("--context-used")?;
                let percent = given.trim_end_matches('%');
                report.context_used = Some(
                    percent
                        .parse()
                        .map_err(|_| format!("--context-used {given} is not a number"))?,
                );
            }
            "--context-tokens" => parse_context_tokens(&mut report, &value("--context-tokens")?)?,
            "--context-window-tokens" => {
                let given = value("--context-window-tokens")?;
                report.context_window_tokens = Some(positive(&argument, &given, "a window size")?);
            }
            "--context-session" => report.context_session = Some(value("--context-session")?),
            "--model" => report.model = Some(value("--model")?),
            "--effort" => report.effort = Some(value("--effort")?),
            "--cost-usd" => {
                let given = value("--cost-usd")?;
                report.cost_usd =
                    Some(given.parse().map_err(|_| format!("--cost-usd {given} is not a number"))?);
            }
            "--subagent-started" | "--subagent-stopped" => {
                set_subagent_change(&mut report, &argument)?;
            }
            "--fact" => {
                let given = value("--fact")?;
                let (key, value) =
                    given.split_once('=').ok_or(format!("--fact {given} is not KEY=VALUE"))?;
                facts.insert(key.to_string(), value.to_string());
            }
            "--waiting" => report.waiting = Some(value("--waiting")?),
            "--until-message-from" => {
                add_wait_senders(&mut report, &value("--until-message-from")?)?;
            }
            "--until-exits" => {
                let given = value("--until-exits")?;
                report.waiting_until_exits = Some(positive(&argument, &given, "a process id")?);
            }
            "--until-time" => {
                let given = value("--until-time")?;
                report.waiting_deadline_after_ms = Some(deadline_after_ms(&given)?);
            }
            "--clear" => report.clear = true,
            "--compacting" => report.compacting = true,
            "--session-name" => report.session_name = Some(value("--session-name")?),
            "--session-id" => report.session = Some(value("--session-id")?),
            "--session-transcript" => transcript_path = Some(value("--session-transcript")?),
            "--session-directory" => session_directory = Some(value("--session-directory")?),
            "--context-cleared" | "--context-compacted" | "--session-started" => {
                set_context_change(&mut report, &argument)?;
            }
            "--context-change-id" => {
                report.context_change_id = Some(value("--context-change-id")?);
            }
            "--agent" => report.harness = value("--agent")?,
            "--submitted-prompt" => report.submitted_prompt = Some(value("--submitted-prompt")?),
            "--submitted-prompt-id" => {
                report.submitted_prompt_id = Some(value("--submitted-prompt-id")?);
            }
            "--accepted-prompt-id" => {
                report.accepted_prompt_id = Some(value("--accepted-prompt-id")?);
            }
            "--state" => report.set_state(parse_state(&value("--state")?)?),
            "--read-messages" => read_messages = Some(parse_hook(&value("--read-messages")?)?),
            "--print-as" => print_as = Some(PrintAs::parse(&value("--print-as")?)?),
            "--help" | "-h" => return Ok(Parsed::Help),
            other => return Err(format!("{other} is not an option")),
        }
    }
    derive_context_used(&mut report);
    validate(&report)?;
    let reading = reading(read_messages, print_as, &report.harness)?;
    report.facts = facts;
    add_claude_title_evidence(&mut report, transcript_path.as_deref());
    if let (Some(session_id), Some(path), Some(directory)) =
        (report.session.as_ref().filter(|id| !id.is_empty()), transcript_path, session_directory)
    {
        report.session_transcript =
            Some(proto::SessionTranscript { session_id: session_id.clone(), path, directory });
    }
    // Distinguish unset from present-but-empty: an empty ZENO_PANE_TOKEN is sent as Some("") so
    // the protocol check and daemon refuse it rather than silently falling back to ZENO_PANE.
    report.token = token.or_else(|| environment("ZENO_PANE_TOKEN"));
    report.pane = resolve_pane(pane, environment("ZENO_PANE"), report.token.is_some())?;
    Ok(Parsed::Report { report: Box::new(report), reading })
}

fn add_claude_title_evidence(report: &mut pane_request::Report, transcript_path: Option<&str>) {
    if report.harness == "claude"
        && let (Some(title), Some(session), Some(path)) = (
            report.session_name.as_deref().filter(|title| !title.is_empty()),
            report.context_session.as_deref(),
            transcript_path,
        )
        && claude_custom_title(Path::new(path), session, title) == Some(true)
    {
        report.facts.insert(CLAUDE_CUSTOM_TITLE.to_string(), title.to_string());
    }
}

fn claude_custom_title(path: &Path, session: &str, title: &str) -> Option<bool> {
    if !path.is_absolute() || path.extension()?.to_str()? != "jsonl" {
        return None;
    }
    // Current Claude Code keeps the custom title beside the transcript. It can outlive the
    // transcript's recent lines, for example when a long session is resumed in a fresh pane.
    if path.file_stem().and_then(|stem| stem.to_str()) == Some(session)
        && read_custom_title(&path.with_extension("").join("custom-title.json"), title)
    {
        return Some(true);
    }
    let (mut file, size_bytes) = open_title_file(path)?;
    let start_bytes = size_bytes.saturating_sub(CLAUDE_TRANSCRIPT_TAIL_BYTES);
    file.seek(SeekFrom::Start(start_bytes)).ok()?;
    let mut tail = Vec::new();
    file.take(CLAUDE_TRANSCRIPT_TAIL_BYTES).read_to_end(&mut tail).ok()?;
    tail.rsplit(|&byte| byte == b'\n').find_map(|line| {
        let line = std::str::from_utf8(line).ok()?;
        if !line.contains("\"custom-title\"") && !line.contains("\"ai-title\"") {
            return None;
        }
        let record: serde_json::Value = serde_json::from_str(line).ok()?;
        if record["sessionId"].as_str()? != session {
            return None;
        }
        match record["type"].as_str()? {
            "custom-title" if record["customTitle"].as_str()? == title => Some(true),
            "ai-title" if record["aiTitle"].as_str()? == title => Some(false),
            _ => None,
        }
    })
}

fn read_custom_title(path: &Path, title: &str) -> bool {
    let Some((file, size_bytes)) = open_title_file(path) else { return false };
    if size_bytes > CLAUDE_TITLE_FILE_BYTES {
        return false;
    }
    let record =
        serde_json::from_reader::<_, serde_json::Value>(file.take(CLAUDE_TITLE_FILE_BYTES));
    record.is_ok_and(|record| record["by"] == "user" && record["customTitle"] == title)
}

fn open_title_file(path: &Path) -> Option<(File, u64)> {
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
    let metadata = file.metadata().ok()?;
    metadata.is_file().then_some((file, metadata.len()))
}

/// What `--read-messages` and `--print-as` ask to read after a report by `agent`, if anything.
fn reading(
    read_messages: Option<Hook>,
    print_as: Option<PrintAs>,
    agent: &str,
) -> Result<Option<Reading>, String> {
    if read_messages.is_some() && agent.is_empty() {
        return Err("--read-messages needs --agent, which says whose messages to read".to_string());
    }
    if print_as.is_some() && read_messages.is_none() {
        return Err(
            "--print-as says how to print what --read-messages reads, so it needs it".to_string()
        );
    }
    Ok(read_messages.map(|hook| Reading { hook, print_as: print_as.unwrap_or_default() }))
}

fn parse_hook(given: &str) -> Result<Hook, String> {
    match given {
        "at-work" => Ok(Hook::AtWork),
        "all" => Ok(Hook::All),
        _ => Err(format!("--read-messages {given} is not at-work or all")),
    }
}

fn parse_token(given: &str) -> Result<String, String> {
    if given.is_empty() {
        return Err("--token cannot be empty".to_string());
    }
    Ok(given.to_string())
}

fn resolve_pane(
    flag: Option<String>,
    env: Option<String>,
    has_token: bool,
) -> Result<String, String> {
    match flag.or_else(|| env.filter(|pane| !pane.is_empty())) {
        Some(pane) => Ok(pane),
        None if has_token => Ok(String::new()),
        None => {
            Err("ZENO_PANE is not set, so this is not running in a Zeno pane; name one with --pane"
                .to_string())
        }
    }
}

/// Fills `context_used` from the two counts when a report gives both and no percent, so every
/// adapter that knows them reports the same measure: the share of the model's whole window.
fn derive_context_used(report: &mut pane_request::Report) {
    use pane_request::report::ContextTokensUpdate;

    if report.context_used.is_some() {
        return;
    }
    if let (Some(ContextTokensUpdate::ContextTokens(tokens)), Some(window)) =
        (&report.context_tokens_update, report.context_window_tokens)
    {
        #[expect(clippy::cast_precision_loss, reason = "a percent needs no more precision")]
        let percent = (*tokens as f64 * 100.0 / window as f64).min(100.0);
        #[expect(clippy::cast_possible_truncation, reason = "between 0 and 100")]
        let percent = percent as f32;
        report.context_used = Some(percent);
    }
}

/// `given` as a number above zero, or why `flag` cannot take it.
fn positive<N: std::str::FromStr + Default + PartialOrd>(
    flag: &str,
    given: &str,
    what: &str,
) -> Result<N, String> {
    given
        .parse()
        .ok()
        .filter(|number| *number > N::default())
        .ok_or(format!("{flag} {given} is not {what}"))
}

fn parse_context_tokens(report: &mut pane_request::Report, given: &str) -> Result<(), String> {
    use pane_request::report::{ClearContextTokens, ContextTokensUpdate};

    report.context_tokens_update = Some(if given.is_empty() {
        ContextTokensUpdate::ClearContextTokens(ClearContextTokens {})
    } else {
        let context_tokens =
            given.parse().map_err(|_| format!("--context-tokens {given} is not a token count"))?;
        ContextTokensUpdate::ContextTokens(context_tokens)
    });
    Ok(())
}

fn parse_state(given: &str) -> Result<proto::AgentState, String> {
    match given {
        "working" => Ok(proto::AgentState::Working),
        "blocked" => Ok(proto::AgentState::Blocked),
        "idle" => Ok(proto::AgentState::Idle),
        _ => Err(format!("--state {given} is not working, blocked or idle")),
    }
}

fn set_subagent_change(report: &mut pane_request::Report, flag: &str) -> Result<(), String> {
    let change = if flag == "--subagent-started" {
        proto::SubagentChange::Started
    } else {
        proto::SubagentChange::Stopped
    };
    match report.subagent() {
        proto::SubagentChange::None => {
            report.set_subagent(change);
            Ok(())
        }
        previous if previous == change => Err(format!("{flag} is given twice")),
        _ => Err("--subagent-started or --subagent-stopped, not both".to_string()),
    }
}

fn set_context_change(report: &mut pane_request::Report, flag: &str) -> Result<(), String> {
    let change = match flag {
        "--context-cleared" => proto::ContextChangeKind::Cleared,
        "--context-compacted" => proto::ContextChangeKind::Compacted,
        _ => proto::ContextChangeKind::SessionStarted,
    };
    match report.context_change() {
        proto::ContextChangeKind::None => {
            report.set_context_change(change);
            Ok(())
        }
        previous if previous == change => Err(format!("{flag} is given twice")),
        _ => Err("--context-cleared, --context-compacted and --session-started say different \
             changes: give one"
            .to_string()),
    }
}

fn validate(report: &pane_request::Report) -> Result<(), String> {
    if report.waiting_until_exits.is_some() && report.waiting.as_deref().is_none_or(str::is_empty) {
        return Err("--until-exits needs --waiting, saying what the agent waits on".to_string());
    }
    if report.waiting_deadline_after_ms.is_some()
        && report.waiting.as_deref().is_none_or(str::is_empty)
    {
        return Err("--until-time needs --waiting, saying what the agent waits on".to_string());
    }
    if !report.waiting_until_messages_from.is_empty() {
        if report.waiting_until_messages_from.len() > crate::facts::WAIT_SENDERS {
            return Err(format!(
                "--until-message-from names {} senders, and a wait may name at most {}",
                report.waiting_until_messages_from.len(),
                crate::facts::WAIT_SENDERS
            ));
        }
        if report.waiting.as_deref().is_none_or(str::is_empty) {
            return Err("--until-message-from needs --waiting".to_string());
        }
        if report.waiting_until_exits.is_some() {
            return Err("use --until-message-from or --until-exits, not both".to_string());
        }
    }
    if report.state.is_some() && report.harness.is_empty() {
        return Err("--state needs --agent, naming the agent that is reporting".to_string());
    }
    if report.session_name.is_some() && report.harness.is_empty() {
        return Err("--session-name needs --agent, naming the agent that is reporting".to_string());
    }
    if report.session.is_some() && report.harness.is_empty() {
        return Err("--session-id needs --agent, naming the agent that is reporting".to_string());
    }
    let reports_a_prompt = report.submitted_prompt.is_some()
        || report.submitted_prompt_id.is_some()
        || report.accepted_prompt_id.is_some();
    if reports_a_prompt && report.harness.is_empty() {
        return Err("--submitted-prompt, --submitted-prompt-id and --accepted-prompt-id need \
                    --agent, naming the agent that is reporting"
            .into());
    }
    if report.submitted_prompt.is_some() != report.submitted_prompt_id.is_some() {
        return Err("--submitted-prompt and --submitted-prompt-id are given together: a \
                    submission is accepted by its id"
            .into());
    }
    if report.compacting && report.harness.is_empty() {
        return Err("--compacting needs --agent, naming the agent that is reporting".to_string());
    }
    if report.context_change() != proto::ContextChangeKind::None && report.harness.is_empty() {
        return Err(
            "--context-cleared, --context-compacted and --session-started need --agent, naming \
             the agent that is reporting"
                .to_string(),
        );
    }
    if report.context_change_id.is_some()
        && report.context_change() == proto::ContextChangeKind::None
    {
        return Err("--context-change-id needs the change it names: --context-cleared, \
                    --context-compacted or --session-started"
            .to_string());
    }
    Ok(())
}

/// What became of the messages a report that landed read for its hook: printed, or none to print
/// or no read asked; or why they were not read or not counted read.
type Messages = Result<(), String>;

/// Sends the report, and reads messages after it when `reading` asks to, giving up once
/// `patience` has passed since it started.
///
/// On a thread of its own, so that one deadline covers dialing as well as every read and
/// write: std cannot time out a Unix socket's connect, and timeouts per step would add up. A
/// report still running when the deadline passes ends with the process.
fn send_within(
    socket: PathBuf,
    report: pane_request::Report,
    reading: Option<Reading>,
    patience: Duration,
) -> Result<Messages, Unreported> {
    let (done, finished) = mpsc::channel();
    let race = Arc::new(Race::default());
    let racing = Arc::clone(&race);
    let dialed = socket.clone();
    let reads = reading.is_some();
    std::thread::Builder::new()
        .name("report".to_string())
        .spawn(move || {
            // A handoff refuses what would change the pane until the new daemon serves the same
            // socket, which is moments later; a hook's report of a state must not be lost to it.
            let sent = loop {
                match send(&socket, report.clone(), reading.as_ref(), &racing) {
                    Err(Unreported::NotReported(problem)) if problem.ends_with(HANDING_OVER) => {
                        racing.refused();
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    sent => break sent,
                }
            };
            let _ = done.send(sent);
        })
        .map_err(|error| {
            Unreported::NotReported(format!("could not start a thread to report from: {error}"))
        })?;
    finished.recv_timeout(patience).unwrap_or_else(|_| {
        if race.give_up() {
            Err(Unreported::NotReported(format!(
                "the daemon at {} did not take the report within {patience:?}, so nothing was \
                 reported; reporting again is safe",
                dialed.display()
            )))
        } else if race.abandon() {
            Err(Unreported::AnswerLost(format!(
                "the daemon took the report and did not answer within {patience:?}"
            )))
        } else if race.skip_read() {
            if !reads {
                return Ok(Ok(()));
            }
            Ok(Err(format!(
                "no messages were read, since the report took longer than {patience:?}; they stay \
                 unread for the next tool call or the doorbell"
            )))
        } else if race.abandon_read() {
            // The read moved nothing, so giving up on it loses nothing.
            Ok(Err(format!(
                "the daemon did not answer the read of messages within {patience:?}; they stay \
                 unread for the next tool call or the doorbell"
            )))
        } else if race.printing() {
            // Printed or being printed: the messages are the model's, and what is left is the
            // daemon counting them read. Cut short, they are handed over again later.
            finished.recv_timeout(PRINT_PATIENCE).unwrap_or(Ok(Ok(())))
        } else {
            Err(Unreported::AnswerLost(format!(
                "the daemon took the report and did not answer within {patience:?}"
            )))
        }
    })
}

/// Between a report's deadline and its write, whichever claims the report first: a deadline that
/// gives up before the write starts stops it from starting, so "nothing was reported" stays
/// true, and one that comes after it says the report may have landed.
#[derive(Debug, Default)]
struct Race(AtomicU8);

impl Race {
    const UNCLAIMED: u8 = 0;
    const WRITING: u8 = 1;
    const GIVEN_UP: u8 = 2;
    const LANDED: u8 = 3;
    const READING: u8 = 4;
    const READ_SKIPPED: u8 = 5;
    const ABANDONED: u8 = 6;
    const PRINTING: u8 = 7;
    const READ_ABANDONED: u8 = 8;

    /// Claims the report for writing; false once the deadline has given it up.
    fn write(&self) -> bool {
        self.claim(Self::UNCLAIMED, Self::WRITING)
    }

    /// The daemon refused what was written, so the report is unclaimed again for a retry.
    fn refused(&self) {
        self.claim(Self::WRITING, Self::UNCLAIMED);
    }

    /// Claims the report for the deadline; false when its write had already started.
    fn give_up(&self) -> bool {
        self.claim(Self::UNCLAIMED, Self::GIVEN_UP)
    }

    /// The daemon took the report, so what is left is reading messages after it.
    fn land(&self) {
        self.claim(Self::WRITING, Self::LANDED);
    }

    /// Claims the report, written and not yet answered, for the deadline: whatever answer comes
    /// later lands nowhere, and no read follows it.
    fn abandon(&self) -> bool {
        self.claim(Self::WRITING, Self::ABANDONED)
    }

    /// Claims the read of messages for sending; false once the deadline has skipped it.
    fn read(&self) -> bool {
        self.claim(Self::LANDED, Self::READING)
    }

    /// Claims the read for the deadline, so it is never sent; false when it was sent already.
    fn skip_read(&self) -> bool {
        self.claim(Self::LANDED, Self::READ_SKIPPED)
    }

    /// Claims the messages read for printing; false once the deadline has given up on the read.
    fn print(&self) -> bool {
        self.claim(Self::READING, Self::PRINTING)
    }

    /// Claims the read, sent and not yet printed, for the deadline, so nothing it read is
    /// printed or counted read; false once printing has started.
    fn abandon_read(&self) -> bool {
        self.claim(Self::READING, Self::READ_ABANDONED)
    }

    fn printing(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::PRINTING
    }

    fn claim(&self, from: u8, to: u8) -> bool {
        self.0.compare_exchange(from, to, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

/// Sends the report and reads its answer, writing it only if `race` lets it, then reads messages
/// on the same connection when `reading` asks to.
/// Adds the senders `given` names, separated by commas, to those `report` waits on.
fn add_wait_senders(report: &mut pane_request::Report, given: &str) -> Result<(), String> {
    for sender in given.split(',').map(str::trim) {
        if sender.is_empty() {
            return Err(format!(
                "--until-message-from {given} names an empty sender; give pane ids, callsigns, \
                 names or @human, separated by commas"
            ));
        }
        if !report.waiting_until_messages_from.iter().any(|known| known == sender) {
            report.waiting_until_messages_from.push(sender.to_string());
        }
    }
    Ok(())
}

/// How long `--until-time given` lets a wait last, in milliseconds.
fn deadline_after_ms(given: &str) -> Result<u64, String> {
    let after = zeno_core::duration::parse(given)
        .map_err(|why| format!("--until-time {given} is not a time to wait: {why}"))?;
    match u64::try_from(after.as_millis()) {
        Ok(0) | Err(_) => {
            Err(format!("--until-time {given} is not a time to wait: give one above zero"))
        }
        Ok(after_ms) => Ok(after_ms),
    }
}

/// Refuses a wait with a deadline for a daemon speaking a `protocol` too old to keep one. A wait
/// declared without it would stand with nothing to end it, which is what the deadline was for.
fn fit_wait_deadline(
    protocol: Option<&proto::Version>,
    report: &pane_request::Report,
) -> Result<(), String> {
    use proto::version::{WAIT_UNTIL_TIME, too_old};
    if report.waiting_deadline_after_ms.is_none() {
        return Ok(());
    }
    match too_old("the daemon", protocol, WAIT_UNTIL_TIME, "end a wait at a deadline", "declared") {
        Some(why) => Err(why),
        None => Ok(()),
    }
}

/// Says the senders `report` waits on as a daemon speaking `protocol` reads them: an older one
/// reads only a single sender, and one older still none.
fn fit_wait_senders(
    protocol: Option<&proto::Version>,
    report: &mut pane_request::Report,
) -> Result<(), String> {
    use proto::version::{WAIT_UNTIL_MESSAGE, WAIT_UNTIL_MESSAGES, too_old};
    let senders = report.waiting_until_messages_from.len();
    let refused = match senders {
        0 => None,
        1 => too_old(
            "the daemon",
            protocol,
            WAIT_UNTIL_MESSAGE,
            "end a wait on a message",
            "declared",
        ),
        _ => too_old(
            "the daemon",
            protocol,
            WAIT_UNTIL_MESSAGES,
            "end a wait on a message from any of several senders",
            "declared",
        ),
    };
    if let Some(why) = refused {
        return Err(why);
    }
    if protocol.copied().unwrap_or_default().minor < WAIT_UNTIL_MESSAGES {
        report.waiting_until_message_from = report.waiting_until_messages_from.pop();
    }
    Ok(())
}

fn send(
    socket: &Path,
    mut report: pane_request::Report,
    reading: Option<&Reading>,
    race: &Race,
) -> Result<Messages, Unreported> {
    let unsent = Unreported::NotReported;
    let mut stream = UnixStream::connect(socket).map_err(|error| {
        unsent(format!("no daemon at {}, so nothing was reported: {error}", socket.display()))
    })?;
    let welcome = connection::open(&mut stream, ConnectionKind::Control, "zeno-daemon report")
        .map_err(|error| unsent(error.to_string()))?;
    if welcome.protocol.unwrap_or_default().minor < proto::version::SESSION_TRANSCRIPTS {
        report.session_transcript = None;
    }
    if report.token.is_some()
        && let Some(why) = proto::version::too_old(
            "the daemon",
            welcome.protocol.as_ref(),
            proto::version::DELEGATED_ATTACHMENTS,
            "accept a delegated attachment token",
            "reported",
        )
    {
        return Err(unsent(why));
    }
    fit_wait_senders(welcome.protocol.as_ref(), &mut report).map_err(unsent)?;
    fit_wait_deadline(welcome.protocol.as_ref(), &report).map_err(unsent)?;
    let pane = report.pane.clone();
    // Read after the report, which the request takes.
    let caller = reading.map(|_| msg_request::Caller {
        pane: Some(report.pane.clone()).filter(|pane| !pane.is_empty()),
        token: report.token.clone(),
        harness: Some(report.harness.clone()),
        offered: offered_here(),
        directory: std::env::current_dir().ok().map(|here| here.display().to_string()),
        as_name: None,
        wake_socket: None,
    });
    let request = proto::Request {
        id: 1,
        service: Some(proto::request::Service::Pane(proto::PaneRequest {
            request: Some(pane_request::Request::Report(report)),
        })),
    };
    if !race.write() {
        return Err(unsent("given up before it was written".to_string()));
    }
    // A write that failed part of the way may still have delivered the report.
    connection::send(&mut stream, &request)
        .map_err(|error| Unreported::AnswerLost(format!("the report was not all sent: {error}")))?;
    // Not subscribed, so the one message coming is the answer.
    let answer = match connection::receive::<proto::ControlMessage>(&mut stream) {
        Ok(Some(proto::ControlMessage {
            message: Some(proto::control_message::Message::Answer(answer)),
        })) => answer,
        Ok(_) => {
            return Err(Unreported::AnswerLost(
                "the daemon took the report and hung up without answering".to_string(),
            ));
        }
        Err(error) => {
            return Err(Unreported::AnswerLost(format!(
                "the daemon took the report and did not answer: {error}"
            )));
        }
    };
    match answer.outcome() {
        proto::Outcome::Done | proto::Outcome::AlreadySo => {}
        proto::Outcome::NotThere => {
            return Err(unsent(format!(
                "the daemon has no pane {pane}; name one by the id, callsign or name `zeno \
                 window` lists it under"
            )));
        }
        _ => return Err(unsent(format!("the daemon refused the report: {}", answer.reason))),
    }
    race.land();
    let (Some(reading), Some(caller)) = (reading, caller) else {
        return Ok(Ok(()));
    };
    // An older daemon cannot read for a hook without making the session a participant.
    if welcome.protocol.unwrap_or_default().minor < proto::version::HOOK_READS || !race.read() {
        return Ok(Ok(()));
    }
    let held = match read(&mut stream, caller.clone(), reading.hook) {
        Ok(Some(held)) => held,
        Ok(None) => return Ok(Ok(())),
        Err(problem) => return Ok(Err(problem)),
    };
    Ok(hand_over(&mut stream, &caller, &held, &reading.print_as, race))
}

/// What a hook's held read gave: the text to hand the model, and how far it reached in each
/// group, which the daemon counts read once the text is handed over.
struct Held {
    text: String,
    through: Vec<(String, u64)>,
}

/// Prints what `held` read on this process's stdout as `print_as` says, which is what the hook
/// hands its model,
/// and only then has the daemon count it read. Prints nothing once the deadline has given up on
/// the read, and counts nothing read that could not be printed: either way the messages stay
/// unread, for the next tool call or the doorbell.
fn hand_over(
    stream: &mut UnixStream,
    caller: &msg_request::Caller,
    held: &Held,
    print_as: &PrintAs,
    race: &Race,
) -> Result<(), String> {
    use std::io::Write;
    if !race.print() {
        return Ok(());
    }
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", print_as.render(&held.text)).and_then(|()| out.flush()).map_err(
        |error| format!("the messages read could not be printed ({error}); they stay unread"),
    )?;
    drop(out);
    for (id, (group, through)) in (3..).zip(&held.through) {
        let request = proto::Request {
            id,
            service: Some(proto::request::Service::Msg(proto::MsgRequest {
                caller: Some(caller.clone()),
                request: Some(msg_request::Request::Ack(msg_request::Ack {
                    group: group.clone(),
                    through: *through,
                    hook: true,
                })),
            })),
        };
        let unacked = |why: String| {
            format!(
                "the messages were printed, and the daemon did not count those in {group} read \
                 ({why}), so they may be handed over again"
            )
        };
        connection::send(stream, &request).map_err(|error| unacked(error.to_string()))?;
        match connection::receive::<proto::ControlMessage>(stream) {
            Ok(Some(proto::ControlMessage {
                message: Some(proto::control_message::Message::Answer(answer)),
            })) if answer.outcome() != proto::Outcome::Refused => {}
            Ok(Some(proto::ControlMessage {
                message: Some(proto::control_message::Message::Answer(answer)),
            })) => return Err(unacked(answer.reason)),
            Ok(_) => return Err(unacked("it hung up without answering".to_string())),
            Err(error) => return Err(unacked(error)),
        }
    }
    Ok(())
}

/// Reads, holding them unread, the messages a hook hands its model, as `zeno msg read` prints
/// them, or nothing when the read found no message: joins and leaves alone are not worth
/// interrupting a model with.
fn read(
    stream: &mut UnixStream,
    caller: msg_request::Caller,
    hook: Hook,
) -> Result<Option<Held>, String> {
    let request = proto::Request {
        id: 2,
        service: Some(proto::request::Service::Msg(proto::MsgRequest {
            caller: Some(caller),
            request: Some(msg_request::Request::Read(msg_request::Read {
                hook: hook.into(),
                held: true,
                ..msg_request::Read::default()
            })),
        })),
    };
    connection::send(stream, &request)
        .map_err(|error| format!("the read of messages was not sent: {error}"))?;
    let answer = match connection::receive::<proto::ControlMessage>(stream) {
        Ok(Some(proto::ControlMessage {
            message: Some(proto::control_message::Message::Answer(answer)),
        })) => answer,
        Ok(_) => return Err("the daemon hung up without answering the read of messages".into()),
        Err(error) => {
            return Err(format!("the daemon did not answer the read of messages: {error}"));
        }
    };
    let Some(proto::answer::Detail::Msg(msg)) = &answer.detail else {
        return Err(format!("the daemon read no messages: {}", answer.reason));
    };
    if answer.outcome() == proto::Outcome::Refused {
        return Err(format!("the daemon refused the read of messages: {}", answer.reason));
    }
    match &msg.answer {
        Some(proto::msg_answer::Answer::Entries(entries)) if reading::holds_a_message(entries) => {
            let through = entries
                .groups
                .iter()
                .filter_map(|group| {
                    let last = group.entries.iter().map(|entry| entry.number).max()?;
                    Some((group.group.clone(), last))
                })
                .collect();
            Ok(Some(Held { text: reading::entries_text(entries, false, &Shown::of(msg)), through }))
        }
        _ => Ok(None),
    }
}

/// The wake sockets this process's environment offers, as `zeno msg` offers them.
fn offered_here() -> Vec<msg_request::Inbox> {
    let environment: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    proto::messaging::offered_wake_sockets(environment.iter().map(|(name, value)| (name, value)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_context_token_option_selects_an_update() {
        use pane_request::report::{ClearContextTokens, ContextTokensUpdate};

        let read = |flags: &[&str]| {
            let Parsed::Report { report, .. } =
                parse(flags.iter().map(ToString::to_string), |_| Some("p1".into())).unwrap()
            else {
                panic!("expected a report");
            };
            report.context_tokens_update
        };
        assert_eq!(
            read(&["--context-tokens", "", "--context-tokens", "0"]),
            Some(ContextTokensUpdate::ContextTokens(0))
        );
        assert_eq!(
            read(&["--context-tokens", "42", "--context-tokens", ""]),
            Some(ContextTokensUpdate::ClearContextTokens(ClearContextTokens {}))
        );
    }

    #[test]
    fn a_sender_condition_needs_a_wait_and_excludes_a_process_condition() {
        let parse =
            |args: &[&str]| parse(args.iter().map(|s| (*s).to_string()), |_| Some("p1".into()));
        let Ok(Parsed::Report { report, .. }) =
            parse(&["--waiting", "review", "--until-message-from", "otter"])
        else {
            panic!("valid sender wait refused")
        };
        assert_eq!(report.waiting_until_messages_from, ["otter"]);
        for args in [
            vec!["--until-message-from", "otter"],
            vec!["--waiting", "", "--until-message-from", "otter"],
            vec!["--waiting", "review", "--until-message-from", ""],
            vec!["--waiting", "review", "--until-message-from", "otter,"],
            vec!["--waiting", "review", "--until-message-from", "otter", "--until-exits", "42"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn a_sender_condition_takes_several_senders_by_comma_and_by_repeating_the_flag() {
        let parse =
            |args: &[&str]| parse(args.iter().map(|s| (*s).to_string()), |_| Some("p1".into()));
        let Ok(Parsed::Report { report, .. }) = parse(&[
            "--waiting",
            "the helpers",
            "--until-message-from",
            "apple, algae",
            "--until-message-from",
            "@human",
            "--until-message-from",
            "apple",
        ]) else {
            panic!("valid sender wait refused")
        };
        assert_eq!(report.waiting_until_messages_from, ["apple", "algae", "@human"]);
        let many = (0..=crate::facts::WAIT_SENDERS).map(|n| format!("p{n}")).collect::<Vec<_>>();
        let many = many.join(",");
        assert!(parse(&["--waiting", "all", "--until-message-from", &many]).is_err());
    }

    #[test]
    fn a_deadline_takes_a_number_with_a_unit_and_needs_a_wait() {
        let parse =
            |args: &[&str]| parse(args.iter().map(|s| (*s).to_string()), |_| Some("p1".into()));
        for (given, after_ms) in
            [("30s", 30_000), ("45m", 2_700_000), ("2h", 7_200_000), ("1d", 86_400_000)]
        {
            let Ok(Parsed::Report { report, .. }) =
                parse(&["--waiting", "the subagents", "--until-time", given])
            else {
                panic!("--until-time {given} refused")
            };
            assert_eq!(report.waiting_deadline_after_ms, Some(after_ms));
        }
        let Ok(Parsed::Report { report, .. }) =
            parse(&["--waiting", "review", "--until-message-from", "otter", "--until-time", "1h"])
        else {
            panic!("a deadline on a sender wait refused")
        };
        assert_eq!(report.waiting_until_messages_from, ["otter"]);
        assert_eq!(report.waiting_deadline_after_ms, Some(3_600_000));
        for args in [
            vec!["--until-time", "45m"],
            vec!["--waiting", "", "--until-time", "45m"],
            vec!["--waiting", "the subagents", "--until-time", "45"],
            vec!["--waiting", "the subagents", "--until-time", "0s"],
            vec!["--waiting", "the subagents", "--until-time", "soon"],
        ] {
            assert!(parse(&args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn a_deadline_is_refused_for_a_daemon_too_old_to_keep_it() {
        let report =
            pane_request::Report { waiting_deadline_after_ms: Some(60_000), ..Default::default() };
        let older = proto::Version { major: 1, minor: proto::version::WAIT_UNTIL_TIME - 1 };
        assert!(fit_wait_deadline(Some(&older), &report).is_err());
        assert!(fit_wait_deadline(Some(&proto::version::PROTOCOL), &report).is_ok());
        assert!(fit_wait_deadline(Some(&older), &pane_request::Report::default()).is_ok());
    }

    #[test]
    fn an_older_daemon_is_sent_one_sender_in_its_own_field_and_refused_several() {
        let with = |senders: &[&str]| pane_request::Report {
            waiting_until_messages_from: senders.iter().map(|s| (*s).to_string()).collect(),
            ..Default::default()
        };
        let older = proto::Version { major: 1, minor: proto::version::WAIT_UNTIL_MESSAGES - 1 };
        let mut one = with(&["otter"]);
        fit_wait_senders(Some(&older), &mut one).unwrap();
        assert_eq!(one.waiting_until_message_from.as_deref(), Some("otter"));
        assert!(one.waiting_until_messages_from.is_empty());
        assert!(fit_wait_senders(Some(&older), &mut with(&["otter", "heron"])).is_err());
        let current = proto::version::PROTOCOL;
        let mut two = with(&["otter", "heron"]);
        fit_wait_senders(Some(&current), &mut two).unwrap();
        assert_eq!(
            (two.waiting_until_message_from, two.waiting_until_messages_from.len()),
            (None, 2)
        );
    }

    fn filled(arguments: &[&str], stdin: &str) -> Result<Vec<String>, String> {
        let arguments = arguments.iter().map(|argument| (*argument).to_string()).collect();
        filled_from(arguments, |_| Ok(stdin.to_string())).map(|filled| filled.arguments)
    }

    #[test]
    fn a_hook_projects_transcript_provenance_only_when_all_three_fields_are_present() {
        let arguments = [
            "--agent",
            "fake",
            "--from",
            "session-id=/session",
            "--from",
            "session-directory=/cwd",
            "--from",
            "session-transcript=/transcript",
        ];
        let report = |input| {
            let flags = filled(&arguments, input).unwrap();
            let Parsed::Report { report, .. } =
                parse(flags.into_iter(), |_| Some("p1".into())).unwrap()
            else {
                panic!("expected a report");
            };
            report
        };
        let complete = report(r#"{"session":"s1","cwd":"/work","transcript":"/session.jsonl"}"#);
        assert_eq!(
            complete.session_transcript,
            Some(proto::SessionTranscript {
                session_id: "s1".into(),
                path: "/session.jsonl".into(),
                directory: "/work".into(),
            })
        );
        let partial = report(r#"{"session":"s1","cwd":"/work"}"#);
        assert_eq!(partial.session.as_deref(), Some("s1"));
        assert!(partial.session_transcript.is_none());
    }

    /// Claude Code's statusline JSON, cut down to what its statusline reports.
    const STATUS: &str = r#"{"model":{"display_name":"Opus"},"effort":{"level":"high"},"context_window":{"used_percentage":42.5},"cost":{"total_cost_usd":1.5},"session_name":null}"#;

    #[test]
    fn from_fills_each_flag_out_of_the_json_on_stdin() {
        let arguments = [
            "--agent",
            "claude",
            "--session-name",
            "",
            "--from",
            "context-used=/context_window/used_percentage",
            "--from",
            "model=/model/display_name",
            "--from",
            "effort=/effort/level",
            "--from",
            "cost-usd=/cost/total_cost_usd",
            "--from",
            "session-name=/session_name",
            "--from",
            "session-id=/session_id",
        ];
        assert_eq!(
            filled(&arguments, STATUS).unwrap(),
            [
                "--agent",
                "claude",
                "--session-name",
                "",
                "--context-used",
                "42.5",
                "--model",
                "Opus",
                "--effort",
                "high",
                "--cost-usd",
                "1.5",
            ],
            "a null and a missing value each leave their flag out"
        );
        let named = STATUS.replace(r#""session_name":null"#, r#""session_name":"🤖 A""#);
        let filled =
            filled(&["--session-name", "", "--from", "session-name=/session_name"], &named);
        let report = parsed(
            &filled
                .unwrap()
                .iter()
                .map(String::as_str)
                .chain(["--agent", "claude"])
                .collect::<Vec<_>>(),
            Some("p1"),
        )
        .unwrap();
        assert_eq!(
            report.session_name.as_deref(),
            Some("🤖 A"),
            "a later flag replaces an earlier"
        );
    }

    #[test]
    fn from_sum_adds_present_integer_pointers_and_skips_a_zero_sum() {
        let arguments = [
            "--from-sum",
            "context-tokens=/context_window/current_usage/input_tokens,/context_window/current_usage/cache_creation_input_tokens,/context_window/current_usage/cache_read_input_tokens",
        ];
        let full = r#"{"context_window":{"current_usage":{"input_tokens":3,"cache_creation_input_tokens":4,"cache_read_input_tokens":43791}}}"#;
        assert_eq!(filled(&arguments, full).unwrap(), ["--context-tokens", "43798"]);

        let partial = r#"{"context_window":{"current_usage":{"input_tokens":100,"cache_read_input_tokens":null}}}"#;
        assert_eq!(filled(&arguments, partial).unwrap(), ["--context-tokens", "100"]);

        for json in [
            r#"{"context_window":{"current_usage":null}}"#,
            r#"{"context_window":{"current_usage":{"input_tokens":0,"cache_creation_input_tokens":0,"cache_read_input_tokens":0}}}"#,
        ] {
            let empty = filled_from(arguments.map(String::from).to_vec(), |_| Ok(json.to_string()))
                .unwrap();
            assert!(empty.arguments.is_empty());
            assert!(empty.came_up_empty);
        }

        let negative = r#"{"context_window":{"current_usage":{"input_tokens":-1}}}"#;
        assert!(filled(&arguments, negative).unwrap_err().contains("non-negative integer"));
        assert!(filled(&["--from-sum", "model=/a"], "{}").unwrap_err().contains("fills only"));
    }

    #[test]
    fn unless_skips_a_report_only_for_a_top_level_value() {
        let unless = |stdin: &str| {
            let arguments = ["--unless", "/agent_id", "--agent", "claude", "--state", "working"];
            filled_from(arguments.map(String::from).to_vec(), |_| Ok(stdin.to_string())).unwrap()
        };
        let limit = |arguments: &[&str]| {
            let mut asked = 0;
            let arguments = arguments.iter().map(|argument| (*argument).to_string()).collect();
            let _ = filled_from(arguments, |limit| {
                asked = limit;
                Ok("{}".to_string())
            });
            asked
        };
        assert_eq!(limit(&["--unless", "/agent_id"]), UNLESS_STDIN_BYTES);
        assert_eq!(limit(&["--unless", "/agent_id", "--from", "model=/m"]), STDIN_BYTES);
        let sub_agent = unless(r#"{"agent_id":"a1","tool_name":"Bash"}"#);
        assert!(sub_agent.skipped);
        let own = unless(
            r#"{"session_id":"s1","tool_input":{"command":"rg '\"agent_id\":' hooks.json"},
                "tool_response":{"stdout":"\"agent_id\": \"a1\""}}"#,
        );
        assert!(!own.skipped, "the text inside a tool's input is not the hook's own key");
        assert_eq!(own.arguments, ["--agent", "claude", "--state", "working"]);
        assert!(!own.came_up_empty, "no --from, so nothing came up empty");
        assert!(!unless(r#"{"agent_id":null}"#).skipped);
        let refused = |arguments: &[&str]| filled(arguments, "{}").unwrap_err();
        assert!(refused(&["--unless"]).contains("needs a JSON pointer"));
        assert!(refused(&["--unless", "agent_id"]).contains("not a JSON pointer"));
    }

    #[test]
    fn from_reads_stdin_only_when_asked_and_refuses_what_it_cannot_fill() {
        let untouched = filled_from(vec!["--clear".to_string()], |_| panic!("stdin was read"));
        let untouched = untouched.unwrap();
        assert_eq!(untouched.arguments, ["--clear"]);
        assert!(!untouched.came_up_empty, "no --from, so nothing came up empty");
        let refused = |arguments: &[&str], stdin: &str| filled(arguments, stdin).unwrap_err();
        assert!(refused(&["--from", "model=/model"], "not json").contains("not one"));
        assert!(refused(&["--from", "clear=/x"], "{}").contains("fills only"));
        assert!(refused(&["--from", "model"], "{}").contains("FLAG=POINTER"));
        assert!(refused(&["--from"], "{}").contains("needs a value"));
        assert!(refused(&["--from", "model=/model"], STATUS).contains("not text or a number"));
    }

    fn parsed(arguments: &[&str], pane: Option<&str>) -> Result<pane_request::Report, String> {
        let arguments = arguments.iter().map(|argument| (*argument).to_string());
        match parse(arguments, |name| (name == "ZENO_PANE").then(|| pane.map(str::to_string))?)? {
            Parsed::Report { report, .. } => Ok(*report),
            Parsed::Help => Err("help".to_string()),
        }
    }

    #[test]
    fn two_counts_and_no_percent_give_the_percent_of_the_whole_window() {
        let used = |arguments: &[&str]| parsed(arguments, Some("p1")).unwrap().context_used;
        let counts = ["--context-tokens", "50000", "--context-window-tokens", "200000"];
        assert_eq!(used(&counts), Some(25.0));
        let stated = [&counts[..], &["--context-used", "40"]].concat();
        assert_eq!(used(&stated), Some(40.0), "a percent given wins");
        assert_eq!(
            used(&["--context-tokens", "300000", "--context-window-tokens", "200000"]),
            Some(100.0),
            "a count past the window is a full window"
        );
        assert_eq!(used(&["--context-tokens", "50000"]), None, "no window, no percent");
        assert_eq!(used(&["--context-window-tokens", "200000"]), None, "no count, no percent");
        assert_eq!(used(&["--context-tokens", "", "--context-window-tokens", "200000"]), None);
        for refused in ["0", "", "-1", "lots"] {
            let given = ["--context-window-tokens", refused];
            assert!(parsed(&given, Some("p1")).is_err(), "{refused:?} was taken");
        }
    }

    /// A statusline names the session its context belongs to, which is not the pane's session id.
    #[test]
    fn a_statusline_names_the_session_its_context_belongs_to() {
        let arguments = ["--agent", "claude", "--from", "context-session=/session_id"];
        let given = filled(&arguments, r#"{"session_id":"0199-c"}"#).unwrap();
        let report = parsed(&given.iter().map(String::as_str).collect::<Vec<_>>(), Some("p1"));
        let report = report.unwrap();
        assert_eq!(report.context_session.as_deref(), Some("0199-c"));
        assert_eq!(report.session, None);
    }

    #[test]
    fn a_report_says_one_change_of_context_and_may_name_it() {
        let change =
            |flag: &str| parsed(&["--agent", "codex", flag], Some("p1")).unwrap().context_change();
        assert_eq!(change("--context-cleared"), proto::ContextChangeKind::Cleared);
        assert_eq!(change("--context-compacted"), proto::ContextChangeKind::Compacted);
        assert_eq!(change("--session-started"), proto::ContextChangeKind::SessionStarted);
        let named = ["--agent", "claude", "--context-compacted", "--context-change-id", "b1"];
        assert_eq!(parsed(&named, Some("p1")).unwrap().context_change_id.as_deref(), Some("b1"));
        let two = ["--agent", "claude", "--context-cleared", "--context-compacted"];
        assert!(parsed(&two, Some("p1")).unwrap_err().contains("give one"));
        let unnamed = ["--agent", "claude", "--context-change-id", "b1"];
        assert!(parsed(&unnamed, Some("p1")).unwrap_err().contains("needs the change"));
    }

    /// A prompt hook hands the daemon the prompt submitted, whatever it holds, with its id; a
    /// hook later in the turn hands it the id of the prompt accepted.
    #[test]
    fn prompt_hooks_report_a_submitted_prompt_and_then_its_acceptance() {
        let arguments = [
            "--agent",
            "claude",
            "--from",
            "submitted-prompt=/prompt",
            "--from",
            "submitted-prompt-id=/prompt_id",
        ];
        let input = r#"{"prompt":"[zeno] g: 1 new (#7)\nmore","prompt_id":"a1"}"#;
        let given = filled(&arguments, input).unwrap();
        let report =
            parsed(&given.iter().map(String::as_str).collect::<Vec<_>>(), Some("p1")).unwrap();
        assert_eq!(report.submitted_prompt.as_deref(), Some("[zeno] g: 1 new (#7)\nmore"));
        assert_eq!(report.submitted_prompt_id.as_deref(), Some("a1"));
        let accepted =
            filled(&["--agent", "claude", "--from", "accepted-prompt-id=/prompt_id"], input)
                .unwrap();
        let report =
            parsed(&accepted.iter().map(String::as_str).collect::<Vec<_>>(), Some("p1")).unwrap();
        assert_eq!(report.accepted_prompt_id.as_deref(), Some("a1"));

        assert!(parsed(&["--accepted-prompt-id", "a1"], Some("p1")).is_err(), "needs its agent");
        let without_id = ["--agent", "claude", "--submitted-prompt", "hi"];
        assert!(parsed(&without_id, Some("p1")).unwrap_err().contains("given together"));
        let nothing =
            filled_from(arguments.iter().map(|argument| (*argument).to_string()).collect(), |_| {
                Ok("{}".to_string())
            });
        assert!(nothing.unwrap().came_up_empty, "a hook handed no prompt reports nothing");
    }

    #[test]
    fn a_change_of_context_needs_its_agent() {
        assert!(parsed(&["--context-compacted"], Some("p1")).is_err());
        assert!(parsed(&["--context-cleared"], Some("p1")).is_err());
        assert!(parsed(&["--session-started"], Some("p1")).is_err());
    }

    /// A hook hands its session's id in the JSON on its standard input, however the session
    /// started, which `--from` reads so the hook needs no JSON tool of its own; input with no id
    /// leaves a report that says nothing, which is not sent.
    #[test]
    fn a_session_id_is_read_from_a_hooks_input() {
        let arguments = ["--agent", "claude", "--from", "session-id=/session_id"];
        let input =
            r#"{"session_id":"0199-a b","hook_event_name":"SessionStart","source":"resume"}"#;
        let given = filled(&arguments, input).unwrap();
        let report = parsed(&given.iter().map(String::as_str).collect::<Vec<_>>(), Some("p1"));
        assert_eq!(report.unwrap().session.as_deref(), Some("0199-a b"));

        let empty = |arguments: &[&str]| {
            let arguments = arguments.iter().map(|argument| (*argument).to_string()).collect();
            filled_from(arguments, |_| Ok(r#"{"source":"startup"}"#.to_string())).unwrap()
        };
        let none = empty(&arguments);
        assert!(none.came_up_empty, "an input with no id fills nothing");
        let report =
            parsed(&none.arguments.iter().map(String::as_str).collect::<Vec<_>>(), Some("p1"));
        assert!(says_nothing(&report.unwrap()), "and the report has nothing to tell");
        assert!(!says_nothing(&parsed(&["--clear"], Some("p1")).unwrap()), "--clear is something");
    }

    #[test]
    fn a_report_names_its_own_pane_and_what_it_was_given() {
        let report = parsed(
            &["--context-used", "42%", "--model", "Opus", "--fact", "branch=main", "--clear"],
            Some("p1"),
        )
        .unwrap();
        assert_eq!(report.pane, "p1");
        assert_eq!(report.context_used, Some(42.0));
        assert_eq!(report.model.as_deref(), Some("Opus"));
        assert_eq!(report.facts.get("branch").map(String::as_str), Some("main"));
        assert!(report.clear);
        let waiting = parsed(&["--waiting", "the full gate"], Some("p1")).unwrap();
        assert_eq!(waiting.waiting.as_deref(), Some("the full gate"));
        let ended = parsed(&["--waiting", ""], Some("p1")).unwrap();
        assert_eq!(ended.waiting.as_deref(), Some(""), "an empty wait is sent, to clear one");
        let on_a_job = parsed(&["--waiting", "the gate", "--until-exits", "4242"], Some("p1"));
        assert_eq!(on_a_job.unwrap().waiting_until_exits, Some(4242));
        let started = parsed(&["--subagent-started", "--pane", "p2"], Some("p1")).unwrap();
        assert_eq!(
            (started.pane.as_str(), started.subagent()),
            ("p2", proto::SubagentChange::Started)
        );
    }

    #[test]
    fn a_state_is_reported_with_the_agent_reporting_it() {
        let report = parsed(&["--agent", "claude", "--state", "blocked"], Some("p1")).unwrap();
        assert_eq!(
            (report.harness.as_str(), report.state()),
            ("claude", proto::AgentState::Blocked)
        );
        assert!(parsed(&["--state", "idle"], Some("p1")).unwrap_err().contains("--agent"));
        assert!(
            parsed(&["--agent", "x", "--state", "done"], Some("p1")).unwrap_err().contains("done")
        );
    }

    #[test]
    fn a_session_name_is_reported_with_the_agent_reporting_it() {
        let named = parsed(&["--agent", "claude", "--session-name", "🤖 A"], Some("p1")).unwrap();
        assert_eq!(named.session_name.as_deref(), Some("🤖 A"));
        let unnamed = parsed(&["--agent", "claude", "--session-name", ""], Some("p1")).unwrap();
        assert_eq!(unnamed.session_name.as_deref(), Some(""), "no name is said, not left out");
        let alone = parsed(&["--session-name", "A"], Some("p1"));
        assert!(alone.unwrap_err().contains("--agent"));
    }

    #[test]
    fn a_session_id_is_reported_with_the_agent_reporting_it() {
        let given = parsed(&["--agent", "codex", "--session-id", "019a-b"], Some("p1")).unwrap();
        assert_eq!(given.session.as_deref(), Some("019a-b"));
        assert!(parsed(&["--session-id", "019a-b"], Some("p1")).unwrap_err().contains("--agent"));
    }

    #[test]
    fn a_report_outside_a_pane_or_with_a_bad_value_says_why() {
        assert!(parsed(&["--model", "x"], None).unwrap_err().contains("ZENO_PANE"));
        assert!(parsed(&["--cost-usd", "lots"], Some("p1")).unwrap_err().contains("--cost-usd"));
        assert!(parsed(&["--fact", "novalue"], Some("p1")).unwrap_err().contains("KEY=VALUE"));
        assert!(parsed(&["--model"], Some("p1")).unwrap_err().contains("needs a value"));
        let alone = parsed(&["--until-exits", "4242"], Some("p1"));
        assert!(alone.unwrap_err().contains("needs --waiting"));
        for pid in ["0", "-1", "job"] {
            let bad = parsed(&["--waiting", "x", "--until-exits", pid], Some("p1"));
            assert!(bad.unwrap_err().contains("not a process id"), "{pid}");
        }
        let twice = parsed(&["--subagent-stopped", "--subagent-stopped"], Some("p1"));
        assert!(twice.unwrap_err().contains("given twice"));
        let both = parsed(&["--subagent-started", "--subagent-stopped"], Some("p1"));
        assert!(
            both.unwrap_err().contains("not both"),
            "a sub-agent cannot start and stop at once"
        );
    }

    /// A deadline that gives a report up before its write starts stops the write, so "nothing was
    /// reported" stays true; one that comes after the write started cannot give it up.
    #[test]
    fn a_report_is_either_given_up_or_written_never_both() {
        let given_up = Race::default();
        assert!(given_up.give_up());
        assert!(!given_up.write(), "written after the deadline said nothing was reported");

        let written = Race::default();
        assert!(written.write());
        assert!(!written.give_up(), "given up after the write started");

        let retried = Race::default();
        assert!(retried.write());
        retried.refused();
        assert!(retried.give_up(), "a refused write leaves the report for the deadline");
    }

    /// A read must never be sent once the deadline has passed: not after the report landed late,
    /// nor after a report the deadline abandoned unanswered lands.
    #[test]
    fn a_read_is_sent_only_before_the_deadline_claims_it() {
        let landed_late = Race::default();
        assert!(landed_late.write());
        landed_late.land();
        assert!(landed_late.skip_read());
        assert!(!landed_late.read(), "read after the deadline skipped it");

        let unanswered = Race::default();
        assert!(unanswered.write());
        assert!(unanswered.abandon());
        unanswered.land();
        assert!(!unanswered.read(), "read after the deadline abandoned the report");

        let reading = Race::default();
        assert!(reading.write());
        reading.land();
        assert!(reading.read());
        assert!(!reading.skip_read() && !reading.abandon());
    }

    /// What a held read gave is printed, and counted read, only if the deadline has not given up
    /// on the read first; once printing has started, the deadline waits for it instead.
    #[test]
    fn what_was_read_is_printed_only_before_the_deadline_gives_up_on_it() {
        let given_up = Race::default();
        assert!(given_up.write());
        given_up.land();
        assert!(given_up.read());
        assert!(given_up.abandon_read());
        assert!(!given_up.print(), "printed after the deadline gave up on the read");

        let printing = Race::default();
        assert!(printing.write());
        printing.land();
        assert!(printing.read());
        assert!(printing.print());
        assert!(!printing.abandon_read() && printing.printing());
    }

    /// A daemon that answers each step just inside a per-step timeout would hold a hook up for
    /// the sum of them: the whole report shares one deadline.
    #[test]
    fn a_report_gives_up_once_its_one_deadline_passes() {
        let socket = std::env::temp_dir().join(format!("zeno-report-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        // Each step inside the patience, both together well past it, and wide apart enough that
        // a loaded machine cannot blur the two outcomes.
        let step = Duration::from_secs(1);
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = connection::receive::<proto::Hello>(&mut stream);
            std::thread::sleep(step);
            let welcome = proto::HelloAnswer {
                answer: Some(proto::hello_answer::Answer::Welcome(proto::Welcome::default())),
            };
            let _ = connection::send(&mut stream, &welcome);
            let Ok(Some(request)) = connection::receive::<proto::Request>(&mut stream) else {
                return;
            };
            std::thread::sleep(step);
            let answer = proto::Answer {
                id: request.id,
                outcome: proto::Outcome::Done.into(),
                ..proto::Answer::default()
            };
            let _ = connection::send(
                &mut stream,
                &proto::ControlMessage {
                    message: Some(proto::control_message::Message::Answer(answer)),
                },
            );
        });

        let started = std::time::Instant::now();
        let sent =
            send_within(socket.clone(), parsed(&[], Some("p1")).unwrap(), None, step + step / 5);
        let took = started.elapsed();
        let _ = std::fs::remove_file(&socket);
        // The report was written before the deadline passed, so it may have landed.
        assert!(
            matches!(&sent, Err(Unreported::AnswerLost(why)) if why.contains("did not answer")),
            "{sent:?}"
        );
        assert!(took < step * 9 / 5, "the report waited {took:?}");
    }

    #[test]
    fn a_report_reads_messages_at_work_or_all_for_the_agent_it_names() {
        let read = |flags: &[&str]| match parse(flags.iter().map(ToString::to_string), |_| {
            Some("p1".into())
        })? {
            Parsed::Report { reading, .. } => Ok(reading.map(|reading| reading.hook)),
            Parsed::Help => Err("help".to_string()),
        };
        assert_eq!(read(&["--agent", "claude", "--state", "working"]), Ok(None));
        assert_eq!(
            read(&["--agent", "claude", "--read-messages", "at-work"]),
            Ok(Some(Hook::AtWork))
        );
        assert_eq!(read(&["--agent", "codex", "--read-messages", "all"]), Ok(Some(Hook::All)));
        assert!(
            read(&["--agent", "codex", "--read-messages", "some"]).unwrap_err().contains("not")
        );
        assert!(read(&["--read-messages", "all"]).unwrap_err().contains("needs --agent"));
    }

    #[test]
    fn print_as_names_how_a_hook_hands_over_what_it_read() {
        let print_as = |flags: &[&str]| match parse(flags.iter().map(ToString::to_string), |_| {
            Some("p1".into())
        })? {
            Parsed::Report { reading, .. } => Ok(reading.map(|reading| reading.print_as)),
            Parsed::Help => Err("help".to_string()),
        };
        let reads = ["--agent", "codex", "--read-messages", "all"];
        assert_eq!(print_as(&reads), Ok(Some(PrintAs::Text)));
        assert_eq!(
            print_as(&[&reads[..], &["--print-as", "context:UserPromptSubmit"]].concat()),
            Ok(Some(PrintAs::Context("UserPromptSubmit".to_string())))
        );
        for wrong in ["context:", "json"] {
            let refused = print_as(&[&reads[..], &["--print-as", wrong]].concat()).unwrap_err();
            assert!(refused.contains("not text or context:EVENT"), "{refused}");
        }
        let alone = print_as(&["--agent", "codex", "--print-as", "text"]).unwrap_err();
        assert!(alone.contains("needs it"), "{alone}");

        let printed = PrintAs::Context("PostToolUse".to_string()).render("say \"hi\"\nthen go");
        let printed: serde_json::Value = serde_json::from_str(&printed).unwrap();
        assert_eq!(
            printed,
            serde_json::json!({ "hookSpecificOutput": {
                "hookEventName": "PostToolUse", "additionalContext": "say \"hi\"\nthen go"
            }})
        );
    }

    #[test]
    fn report_reads_token_from_env_or_flag_allows_omitted_pane_and_refuses_empty_flag() {
        let from_env = parse(["--context-used", "50"].into_iter().map(String::from), |name| {
            (name == "ZENO_PANE_TOKEN").then(|| "mdt_tok".to_string())
        })
        .unwrap();
        let Parsed::Report { report, .. } = from_env else { panic!("expected report") };
        assert_eq!(report.token.as_deref(), Some("mdt_tok"));
        assert_eq!(report.pane, "");

        let from_flag = parse(
            ["--token", "mdt_flag", "--pane", "p2", "--context-used", "10"]
                .into_iter()
                .map(String::from),
            |_| None,
        )
        .unwrap();
        let Parsed::Report { report, .. } = from_flag else { panic!("expected report") };
        assert_eq!(report.token.as_deref(), Some("mdt_flag"));
        assert_eq!(report.pane, "p2");

        let empty_flag =
            parse(["--token", ""].into_iter().map(String::from), |_| Some("p1".to_string()));
        assert!(empty_flag.is_err(), "explicit empty --token must be refused");
    }
}
