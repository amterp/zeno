use serde::{Deserialize, Serialize};
use zeno_msg::PolicyFields;
use zeno_verbs::Verb;

/// A change to a message group: the verbs `msg.group_new` to `msg.resume`, which do what `zeno msg
/// group`, `zeno msg pause` and `zeno msg resume` do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "verb", rename_all = "snake_case")]
pub enum GroupChange {
    /// Makes the group on the daemon asked. `policy` is laid over what a new group starts with.
    New {
        members: Vec<String>,
        policy: PolicyFields,
    },
    /// Changes the fields `policy` gives, and no others.
    Set {
        policy: PolicyFields,
    },
    Add {
        members: Vec<String>,
    },
    Remove {
        members: Vec<String>,
    },
    Delete,
    Pause,
    Resume,
}

impl GroupChange {
    pub fn verb(&self) -> Verb {
        match self {
            GroupChange::New { .. } => Verb::GroupNew,
            GroupChange::Set { .. } => Verb::GroupSet,
            GroupChange::Add { .. } => Verb::GroupAdd,
            GroupChange::Remove { .. } => Verb::GroupRemove,
            GroupChange::Delete => Verb::GroupDelete,
            GroupChange::Pause => Verb::GroupPause,
            GroupChange::Resume => Verb::GroupResume,
        }
    }

    /// What an operation's name is bound to by this change of `group`: the group, and whom it
    /// adds or removes.
    pub(crate) fn target(&self, group: &str) -> String {
        match self {
            GroupChange::Add { members } | GroupChange::Remove { members } => {
                let mut members = members.clone();
                members.sort();
                format!("{group}\n{}", members.join("\n"))
            }
            _ => group.to_string(),
        }
    }
}
