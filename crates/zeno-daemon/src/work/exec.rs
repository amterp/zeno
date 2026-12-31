//! A program run to its end on another machine, as `zeno.exec` with a file as its directory asks.
//!
//! It belongs to the call: it ends when nobody waits for it any more, and a lost connection is
//! that too.

use std::time::Duration;

use zeno_core::file_ref::FileRef;
use zeno_daemon_proto::work_answer::{Answer, ProgramResult, ProgramStarted};
use zeno_daemon_proto::work_request::{Request, RunProgram};
use zeno_daemon_proto::{WorkAnswer, WorkFailure};
use zeno_lua::host::{
    DEFAULT_EXEC_CONCURRENCY, Exec, ExecResult, IoFailure, MAX_EXEC_OUTPUT_BYTES, MAX_EXEC_TIMEOUT,
};
use zeno_lua::spawn_output::StdoutMatch;

use super::streams::Stream;
use super::{Asked, Here, Run, Ticket, Work, failure};
use crate::clock;
use crate::programs;
use crate::session::Shared;

/// Told what a program came to. Like [`Done`](super::Done), it must only pass it on.
pub(crate) type Ended = Box<dyn FnOnce(ExecResult) + Send>;

impl Work {
    /// Runs a program in `directory`, on its machine, as `zeno.exec` does. It is asked for once,
    /// so when the connection is lost at the wrong moment, whether it ran is `unknown`.
    ///
    /// A program run here takes none of the plugins' places.
    pub(crate) fn exec(&self, run: &Run, directory: &FileRef, exec: Exec, ended: Ended) -> Ticket {
        let failed = |why| ExecResult { failure: Some(why), ..ExecResult::default() };
        let mut exec = exec;
        exec.cwd = Some(directory.path.clone());
        let asked = Asked {
            request: Request::RunProgram(to_wire(&exec)),
            content: exec.stdin.clone(),
            repeats: false,
            runs_for: Some(exec.timeout),
        };
        self.begin(
            run,
            directory,
            asked,
            move |here: &Here| execute(here.shared, exec, &|| here.cancel.is_cancelled()),
            |content, answer| match answer {
                Answer::ProgramResult(result) => from_wire(content, result),
                _ => None,
            },
            Box::new(move |result| ended(result.unwrap_or_else(failed))),
        )
    }
}

fn execute(
    shared: &Shared,
    request: Exec,
    cancelled: &dyn Fn() -> bool,
) -> Result<ExecResult, IoFailure> {
    let matcher = request.pattern.as_deref().map(StdoutMatch::new).transpose()?;
    let environment = shared.plugins.login().environment();
    let started = clock::machine_now();
    let mut run = programs::Run { request, matcher, environment, started };
    let mut result = programs::execute(&mut run, cancelled);
    result.failure = result.failure.map(failure::worded);
    Ok(result)
}

/// Runs the program that `stream` asked for. Gives its output and how it ended.
pub(super) fn serve(
    shared: &Shared,
    stream: &Stream,
    asked: RunProgram,
    stdin: Vec<u8>,
) -> Result<(Vec<u8>, WorkAnswer), IoFailure> {
    stream.answer(WorkAnswer { answer: Some(Answer::ProgramStarted(ProgramStarted::default())) });
    let max_output_bytes = usize::try_from(asked.max_output_bytes).unwrap_or(usize::MAX);
    let request = Exec {
        argv: asked.argv,
        cwd: Some(asked.cwd),
        env: asked.env.into_iter().collect(),
        stdin,
        pattern: asked.pattern,
        timeout: Duration::from_millis(asked.timeout_ms).min(MAX_EXEC_TIMEOUT),
        max_output_bytes: max_output_bytes.min(MAX_EXEC_OUTPUT_BYTES),
        concurrency: DEFAULT_EXEC_CONCURRENCY,
        state_concurrency: None,
    };
    if request.argv.is_empty() {
        return Err(failure::said("io_error", "It named no program.".to_string()));
    }
    let mut result = execute(shared, request, &|| stream.is_closed())?;
    let mut output = std::mem::take(&mut result.stdout);
    let stdout_bytes = output.len() as u64;
    output.append(&mut result.stderr);
    let answer = ProgramResult {
        exit_code: result.exit_code,
        signal: result.signal,
        stdout_bytes,
        stdout_truncated: result.stdout_truncated,
        stderr_truncated: result.stderr_truncated,
        timed_out: result.timed_out,
        matched: result.matched,
        duration_ms: result.duration_ms,
        failure: result.failure.map(failure::to_wire),
    };
    Ok((output, WorkAnswer { answer: Some(Answer::ProgramResult(answer)) }))
}

fn to_wire(exec: &Exec) -> RunProgram {
    RunProgram {
        argv: exec.argv.clone(),
        cwd: exec.cwd.clone().unwrap_or_default(),
        env: exec.env.clone().into_iter().collect(),
        pattern: exec.pattern.clone(),
        timeout_ms: u64::try_from(exec.timeout.as_millis()).unwrap_or(u64::MAX),
        max_output_bytes: exec.max_output_bytes as u64,
    }
}

/// None when the result says that there is more output than came.
fn from_wire(mut output: Vec<u8>, result: ProgramResult) -> Option<ExecResult> {
    let stdout_bytes = usize::try_from(result.stdout_bytes).ok()?;
    if stdout_bytes > output.len() {
        return None;
    }
    let stderr = output.split_off(stdout_bytes);
    Some(ExecResult {
        exit_code: result.exit_code,
        signal: result.signal,
        stdout: output,
        stderr,
        stdout_truncated: result.stdout_truncated,
        stderr_truncated: result.stderr_truncated,
        timed_out: result.timed_out,
        matched: result.matched,
        duration_ms: result.duration_ms,
        failure: result.failure.map(|why: WorkFailure| failure::from_wire(why)),
    })
}
