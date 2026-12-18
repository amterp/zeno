//! The log `zeno.msg.history` finds for a test's group, paged as a daemon pages a real one.

use serde::{Deserialize, Serialize};

use crate::host::{HistoryAsked, Json};

/// What a test says of a group's log.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct GivenLog {
    entries: Vec<Json>,
    held_after: u64,
    deleted: bool,
}

/// A group's log, oldest entry first.
#[derive(Clone, Debug, Default)]
pub struct GroupLog {
    pub entries: Vec<zeno_api::Entry>,
    pub held_after: u64,
    pub deleted: bool,
}

impl GivenLog {
    pub(super) fn project(self) -> Result<GroupLog, String> {
        let mut last = self.held_after;
        let mut entries = Vec::with_capacity(self.entries.len());
        for given in &self.entries {
            let mut entry = entry(given)?;
            if entry.number == 0 {
                entry.number = last + 1;
            }
            if entry.number <= last {
                return Err(format!("entry {} does not come after {last}", entry.number));
            }
            last = entry.number;
            entries.push(entry);
        }
        Ok(GroupLog { entries, held_after: self.held_after, deleted: self.deleted })
    }
}

pub(super) fn entry(given: &Json) -> Result<zeno_api::Entry, String> {
    super::project::project("zeno.api.Entry", given)
}

impl GroupLog {
    pub(super) fn page(&self, asked: &HistoryAsked) -> zeno_api::Page {
        let through = if asked.through == 0 { u64::MAX } else { asked.through };
        let range: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.number > asked.after && entry.number <= through)
            .collect();
        let left_out = range.len().saturating_sub(asked.limit as usize);
        zeno_api::Page {
            group: asked.group.clone(),
            entries: range[left_out..].iter().map(|&entry| entry.clone()).collect(),
            more: left_out > 0,
            held_after: self.held_after,
            deleted: self.deleted,
        }
    }
}
