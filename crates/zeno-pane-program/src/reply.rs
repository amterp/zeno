//! How what a program asked for ended, as its `answer` says it.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value as Json, json};
use zeno_core::plugin_prompt::PluginAsks;
use zeno_lua::host::{ExecResult, FileAnswer, FilesCopied, IoFailure, PaneAnswer, SpawnExit};
use zeno_lua::prompt::{Accepted, Asks};
use zeno_rows::{JsonMap, Page};
use zeno_verbs::{Detail, Ending, Outcome, Reason};

/// The answer to a request, but for its `id`.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    result: Option<JsonMap>,
    wrong: Option<Wrong>,
}

#[derive(Debug, Clone, PartialEq)]
struct Wrong {
    /// None for a command that ran and failed.
    reason: Option<String>,
    error: String,
}

impl Wrong {
    fn of(failure: IoFailure) -> Wrong {
        let IoFailure { reason, error } = failure.worded();
        Wrong { reason: Some(reason.to_string()), error: error.unwrap_or_default() }
    }
}

impl Reply {
    pub fn done(result: JsonMap) -> Reply {
        Reply { result: Some(result), wrong: None }
    }

    /// Zeno did not do it, or does not know whether it was done.
    pub fn failed(reason: &str, error: impl Into<String>) -> Reply {
        let wrong = Wrong { reason: Some(reason.to_string()), error: error.into() };
        Reply { result: None, wrong: Some(wrong) }
    }

    pub fn of_failure(failure: IoFailure) -> Reply {
        Reply { result: None, wrong: Some(Wrong::of(failure)) }
    }

    fn ran(result: JsonMap, error: Option<String>) -> Reply {
        let wrong = error.map(|error| Wrong { reason: None, error });
        Reply { result: Some(result), wrong }
    }

    pub fn of_exec(mut ended: ExecResult) -> Reply {
        if let Some(failure) = ended.failure.take() {
            return Reply::of_failure(failure);
        }
        let error = ended.error();
        let mut result = ended_by(ended.exit_code, ended.signal);
        put_bytes(&mut result, "stdout", ended.stdout);
        put_bytes(&mut result, "stderr", ended.stderr);
        result.extend([
            ("stdout_truncated".to_string(), ended.stdout_truncated.into()),
            ("stderr_truncated".to_string(), ended.stderr_truncated.into()),
            ("timed_out".to_string(), ended.timed_out.into()),
            ("duration_ms".to_string(), ended.duration_ms.into()),
        ]);
        Reply::ran(result, error)
    }

    pub fn of_exit(exit: SpawnExit) -> Reply {
        let SpawnExit { exit_code, signal, reason, error } = exit;
        if let Some(reason) = reason {
            return Reply::of_failure(IoFailure { reason, error });
        }
        let error = error.or_else(|| match (exit_code, signal) {
            (Some(0), _) => None,
            (Some(code), _) => Some(format!("it ended with exit code {code}")),
            (None, Some(signal)) => Some(format!("signal {signal} ended it")),
            (None, None) => Some("it failed and did not say why".to_string()),
        });
        Reply::ran(ended_by(exit_code, signal), error)
    }

    pub fn of_file(answer: Result<FileAnswer, IoFailure>) -> Reply {
        let mut result = JsonMap::new();
        match answer {
            Err(failure) => return Reply::of_failure(failure),
            Ok(FileAnswer::Read(content)) => {
                result.insert("bytes".into(), content.len().into());
                put_bytes(&mut result, "content", content);
            }
            Ok(FileAnswer::Written(bytes)) => drop(result.insert("bytes".into(), bytes.into())),
            Ok(FileAnswer::Stat(stat)) => {
                result.insert("exists".into(), stat.is_some().into());
                if let Some(stat) = stat {
                    result.insert("kind".into(), stat.kind.into());
                    result.insert("size_bytes".into(), stat.size_bytes.into());
                    let at_ms = stat.modified_at_ms;
                    result.extend(at_ms.map(|at_ms| ("modified_at_ms".into(), at_ms.into())));
                }
            }
        }
        Reply::done(result)
    }

    /// A copy that failed says which files arrived before that.
    pub fn of_copy(copied: FilesCopied) -> Reply {
        let FilesCopied { files, failure } = copied;
        let result = JsonMap::from_iter([("files".to_string(), json!(files))]);
        Reply { result: Some(result), wrong: failure.map(Wrong::of) }
    }

    pub fn of_page(page: Result<Page, String>) -> Reply {
        let Page { total, matching, from, items, at } = match page {
            Ok(page) => page,
            Err(error) => return Reply::failed("failed", error),
        };
        let items: Vec<Json> = items.iter().map(zeno_rows::Item::to_json).collect();
        let mut result = JsonMap::from_iter([
            ("total".to_string(), Json::from(total)),
            ("matching".to_string(), matching.into()),
            ("from".to_string(), from.into()),
            ("items".to_string(), items.into()),
        ]);
        if let Some(at) = at {
            result.insert("at".into(), json!({ "index": at.index, "exact": at.exact }));
        }
        Reply::done(result)
    }

    /// The person's answer to `asks`. One that the question did not offer counts as none.
    pub fn of_person(asks: &Asks, answer: PaneAnswer) -> Reply {
        let said = match answer {
            PaneAnswer::Given(reply) => asks.accepts(Some(reply)),
            PaneAnswer::Nothing => Accepted::Nothing,
            PaneAnswer::NoWindow => {
                return Reply::failed("no_window", "no window can ask the person here");
            }
        };
        let (name, nothing) = match &asks.kind {
            PluginAsks::Pick(_) => ("picked", Json::Null),
            PluginAsks::Input { .. } => ("text", Json::Null),
            PluginAsks::Confirm(_) => ("confirmed", false.into()),
        };
        let said = match said {
            Accepted::Nothing => nothing,
            Accepted::Text(text) => text.into(),
            Accepted::Picked(ids) => ids.into(),
            Accepted::Yes => true.into(),
        };
        Reply::done(JsonMap::from_iter([(name.to_string(), said)]))
    }

    /// How a call of another pane's method, or the opening of a pane, ended.
    pub fn of_ending(ending: Ending) -> Reply {
        let Ending { outcome, reason, detail, .. } = ending;
        if outcome == Outcome::Done {
            return Reply::done(match detail {
                Some(Detail::Returned { result, .. }) => {
                    JsonMap::from_iter([("result".to_string(), result)])
                }
                Some(Detail::Made { pane, callsign }) => JsonMap::from_iter([
                    ("pane".to_string(), pane.into()),
                    ("callsign".to_string(), callsign.into()),
                ]),
                _ => JsonMap::new(),
            });
        }
        let word = match outcome {
            Outcome::Unknown => "unknown",
            _ => reason.map_or(outcome.as_str(), Reason::as_str),
        };
        let error = match detail {
            Some(Detail::Explanation { message }) => message,
            _ => match reason {
                Some(Reason::NoPane) => "no such pane is open".to_string(),
                Some(Reason::Unreachable) => "its machine is not connected".to_string(),
                _ if outcome == Outcome::Unknown => {
                    "Zeno did not hear how it ended, so it may have happened".to_string()
                }
                _ => format!("Zeno could not do it: {}", word.replace('_', " ")),
            },
        };
        Reply::failed(word, error)
    }

    pub(crate) fn size_bytes(&self) -> usize {
        self.result.iter().flat_map(JsonMap::values).map(size_bytes).sum()
    }

    pub(crate) fn written(&self, seq: u64, id: u64) -> Json {
        let Reply { result, wrong } = self;
        let mut answer = json!({ "type": "answer", "seq": seq, "id": id, "ok": wrong.is_none() });
        if let Some(result) = result {
            answer["result"] = result.clone().into();
        }
        if let Some(Wrong { reason, error }) = wrong {
            answer["error"] = error.as_str().into();
            if let Some(reason) = reason {
                answer["reason"] = reason.as_str().into();
            }
        }
        answer
    }
}

fn ended_by(exit_code: Option<i32>, signal: Option<i32>) -> JsonMap {
    let exit_code = exit_code.map(|code| ("exit_code".to_string(), Json::from(code)));
    let signal = signal.map(|signal| ("signal".to_string(), Json::from(signal)));
    exit_code.into_iter().chain(signal).collect()
}

/// Sets `name` to the text that `bytes` are. Others go in base64 under another name.
fn put_bytes(result: &mut JsonMap, name: &str, bytes: Vec<u8>) {
    match String::from_utf8(bytes) {
        Ok(text) => result.insert(name.to_string(), text.into()),
        Err(other) => {
            result.insert(format!("{name}_base64"), BASE64.encode(other.as_bytes()).into())
        }
    };
}

/// About how much room a value takes.
fn size_bytes(value: &Json) -> usize {
    size_of::<Json>()
        + match value {
            Json::String(text) => text.len(),
            Json::Array(items) => items.iter().map(size_bytes).sum(),
            Json::Object(parts) => {
                parts.iter().map(|(name, part)| name.len() + size_bytes(part)).sum()
            }
            Json::Null | Json::Bool(_) | Json::Number(_) => 0,
        }
}

#[cfg(test)]
mod tests;
