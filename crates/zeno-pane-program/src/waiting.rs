//! What waits for the program to read it.

use std::collections::VecDeque;

use serde_json::{Value as Json, json};
use zeno_core::file_ref::FileRef;
use zeno_lua::host::OutputStream;
use zeno_lua::pane_code::{Call, CameAt, Place, Queued};
use zeno_rows::{JsonMap, Key, Size};

use crate::reply::Reply;

/// A message to the program but for its number, which it gets as it leaves. `ask` is not among
/// them, since each list knows what it needs.
#[derive(Debug)]
pub(crate) enum ToProgram {
    Open(JsonMap),
    Changed(Changed),
    Key {
        name: String,
        chord: String,
        came: CameAt,
        held: Held,
    },
    Submit {
        input: String,
        text: String,
        came: CameAt,
        held: Held,
    },
    InputCanceled {
        input: String,
        came: CameAt,
        held: Held,
    },
    Drop {
        files: Vec<FileRef>,
        list: Option<String>,
        item: Option<Key>,
        held: Held,
    },
    Call {
        id: u64,
        call: Call,
    },
    /// The call with this id is to be canceled. By the time this leaves the call has left too.
    Cancel {
        id: u64,
    },
    Resize(Size),
    Shown {
        on_screen: bool,
    },
    /// How the request with this id ended.
    Answer {
        id: u64,
        reply: Reply,
    },
    /// Output of the command that the request with this id started.
    Lines {
        id: u64,
        stream: OutputStream,
        lines: Vec<String>,
        truncated: bool,
    },
    /// The list that the request with this id opened has something newer.
    ListChanged {
        id: u64,
    },
    /// The last one. It `restarts` unless the pane closes, if only once its type can run again.
    Close {
        restarts: bool,
    },
}

/// An input whose message is for the program. It keeps its place in the pane's queue until the
/// message is written, and only then is it done.
#[derive(Debug)]
pub(crate) enum Held {
    Place(#[expect(dead_code, reason = "dropping it frees it")] Place),
    Input(Box<Queued>),
}

impl Held {
    pub(crate) fn of(queued: Queued) -> Held {
        queued.waits();
        Held::Input(Box::new(queued))
    }

    pub(crate) fn finish(self) {
        if let Held::Input(queued) = self {
            queued.done();
        }
    }
}

/// What Zeno changed since the program last heard.
#[derive(Debug, Default)]
pub(crate) struct Changed {
    /// Null for a field that has no value now.
    pub(crate) fields: JsonMap,
    pub(crate) focus: Option<String>,
}

/// The messages in the order things happened. How many there can be follows from what they are:
/// inputs, calls and requests have limits of their own, a command waits while its output is not
/// read, and the others are joined.
#[derive(Debug, Default)]
pub(crate) struct Waiting(VecDeque<ToProgram>);

impl Waiting {
    pub(crate) fn push(&mut self, message: ToProgram) {
        if let ToProgram::ListChanged { id } = &message
            && self.tells_of_list(*id)
        {
            return;
        }
        match (&message, self.0.back_mut()) {
            (ToProgram::Changed(_), Some(ToProgram::Changed(waits))) => {
                let ToProgram::Changed(changed) = message else { return };
                waits.fields.extend(changed.fields);
                waits.focus = changed.focus.or(waits.focus.take());
                return;
            }
            (ToProgram::Resize(_), _) => {
                self.0.retain(|waits| !matches!(waits, ToProgram::Resize(_)));
            }
            (ToProgram::Shown { .. }, _) => {
                self.0.retain(|waits| !matches!(waits, ToProgram::Shown { .. }));
            }
            _ => {}
        }
        self.0.push_back(message);
    }

    pub(crate) fn pop(&mut self) -> Option<ToProgram> {
        self.0.pop_front()
    }

    fn tells_of_list(&self, list: u64) -> bool {
        self.0.iter().any(|waits| matches!(waits, ToProgram::ListChanged { id } if *id == list))
    }

    /// Takes out what there is to say of a list that is closed.
    pub(crate) fn forget_list(&mut self, list: u64) {
        self.0.retain(|waits| !matches!(waits, ToProgram::ListChanged { id } if *id == list));
    }

    /// Takes out the cancel of a call that has ended.
    pub(crate) fn forget_cancel(&mut self, call: u64) {
        self.0.retain(|waits| !matches!(waits, ToProgram::Cancel { id } if *id == call));
    }

    /// Whether the program has yet to hear output of this request's command.
    pub(crate) fn has_lines(&self, request: u64) -> bool {
        self.0.iter().any(|waits| matches!(waits, ToProgram::Lines { id, .. } if *id == request))
    }

    /// About how much room the answers take that the program has not read.
    pub(crate) fn answers_bytes(&self) -> usize {
        let answers = self.0.iter().filter_map(|waits| match waits {
            ToProgram::Answer { reply, .. } => Some(reply.size_bytes()),
            _ => None,
        });
        answers.sum()
    }

    /// Whether the program has yet to hear that Zeno changed this field.
    pub(crate) fn changes(&self, field: &str) -> bool {
        self.changed().any(|changed| changed.fields.contains_key(field))
    }

    pub(crate) fn moves_focus(&self) -> bool {
        self.changed().any(|changed| changed.focus.is_some())
    }

    fn changed(&self) -> impl Iterator<Item = &Changed> {
        self.0.iter().filter_map(|waits| match waits {
            ToProgram::Changed(changed) => Some(changed),
            _ => None,
        })
    }

    /// Takes out a call that the program has not heard of.
    pub(crate) fn withdraw(&mut self, call: u64) -> bool {
        let count = self.0.len();
        self.0.retain(|waits| !matches!(waits, ToProgram::Call { id, .. } if *id == call));
        self.0.len() < count
    }

    pub(crate) fn calls(&self) -> impl Iterator<Item = u64> {
        self.0.iter().filter_map(|waits| match waits {
            ToProgram::Call { id, .. } => Some(*id),
            _ => None,
        })
    }
}

impl ToProgram {
    pub(crate) fn into_held(self) -> Option<Held> {
        match self {
            ToProgram::Key { held, .. }
            | ToProgram::Submit { held, .. }
            | ToProgram::InputCanceled { held, .. }
            | ToProgram::Drop { held, .. } => Some(held),
            _ => None,
        }
    }

    /// The message with its number, but for `call_seq`, which a `cancel` names its call by.
    pub(crate) fn written(&self, seq: u64, call_seq: Option<u64>) -> Json {
        match self {
            ToProgram::Open(open) => {
                let mut open = open.clone();
                open.insert("seq".to_string(), seq.into());
                open.insert("type".to_string(), "open".into());
                Json::Object(open)
            }
            ToProgram::Changed(Changed { fields, focus }) => {
                let mut message = json!({ "type": "changed", "seq": seq, "fields": fields });
                if let Some(focus) = focus {
                    message["focus"] = focus.as_str().into();
                }
                message
            }
            ToProgram::Key { name, chord, .. } => {
                json!({ "type": "key", "seq": seq, "name": name, "chord": chord })
            }
            ToProgram::Submit { input, text, .. } => {
                json!({ "type": "submit", "seq": seq, "input": input, "text": text })
            }
            ToProgram::InputCanceled { input, .. } => {
                json!({ "type": "input_canceled", "seq": seq, "input": input })
            }
            ToProgram::Drop { files, list, item, .. } => {
                let mut message = json!({ "type": "drop", "seq": seq, "files": files });
                if let Some(list) = list {
                    message["list"] = list.as_str().into();
                }
                if let Some(item) = item {
                    message["item"] = item.to_json();
                }
                message
            }
            ToProgram::Call { call: Call { method, args, caller, .. }, .. } => {
                let mut message =
                    json!({ "type": "call", "seq": seq, "method": method, "args": args });
                if let Some(caller) = caller {
                    message["caller"] = caller.as_str().into();
                }
                message
            }
            ToProgram::Cancel { .. } => json!({ "type": "cancel", "seq": seq, "call": call_seq }),
            ToProgram::Resize(size) => {
                json!({ "type": "resize", "seq": seq, "size": size_json(*size) })
            }
            ToProgram::Shown { on_screen } => {
                json!({ "type": "shown", "seq": seq, "on_screen": on_screen })
            }
            ToProgram::Answer { id, reply } => reply.written(seq, *id),
            ToProgram::Lines { id, stream, lines, truncated } => {
                let stream = match stream {
                    OutputStream::Stdout => "stdout",
                    OutputStream::Stderr => "stderr",
                };
                let mut message = json!({
                    "type": "lines", "seq": seq, "id": id, "stream": stream, "lines": lines,
                });
                if *truncated {
                    message["truncated"] = true.into();
                }
                message
            }
            ToProgram::ListChanged { id } => {
                json!({ "type": "list_changed", "seq": seq, "id": id })
            }
            ToProgram::Close { restarts } => {
                let reason = if *restarts { "restart" } else { "closed" };
                json!({ "type": "close", "seq": seq, "reason": reason })
            }
        }
    }
}

pub(crate) fn size_json(size: Size) -> Json {
    json!({ "cols": size.cols, "rows": size.rows })
}
