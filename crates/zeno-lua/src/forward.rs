use serde::{Deserialize, Serialize};
use zeno_verbs::Verb;

/// A change to the SSH forwards: the verbs `forward.add`, `forward.remove` and `forward.open`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum ForwardChange {
    /// `listen` and `to` are each a port or an absolute socket path. `listen` is on this machine
    /// and `to` on `machine`, or the other way round with `reverse`.
    Add {
        machine: String,
        reverse: bool,
        listen: String,
        to: String,
    },
    Remove {
        id: String,
    },
    /// Forwards a port the pane's processes listen on, for as long as the pane is open.
    Open {
        pane: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
    },
}

impl ForwardChange {
    pub fn verb(&self) -> Verb {
        match self {
            ForwardChange::Add { .. } => Verb::ForwardAdd,
            ForwardChange::Remove { .. } => Verb::ForwardRemove,
            ForwardChange::Open { .. } => Verb::ForwardOpen,
        }
    }

    /// What an operation's name is bound to by this change.
    pub(crate) fn target(&self) -> String {
        match self {
            ForwardChange::Add { machine, reverse, listen, to } => {
                let way = if *reverse { "reverse" } else { "forward" };
                [machine, way, listen, to].join("\n")
            }
            ForwardChange::Remove { id } => id.clone(),
            ForwardChange::Open { pane, port } => {
                port.map_or_else(|| pane.clone(), |port| format!("{pane}\n{port}"))
            }
        }
    }
}
