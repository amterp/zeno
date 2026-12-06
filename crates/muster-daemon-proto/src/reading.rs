//! What a read of messages prints, in the one place both printers read it: `muster msg read`, and
//! a harness hook's `muster-daemon report --read-messages`, which hands the same text to a model
//! at work. Two copies would drift, and an agent would see one framing from its own reads and
//! another from its hooks.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use muster_core::posting::is_human;

use crate::messaging::{LOG, POST, command};
use crate::msg_answer::{self, entry::What};

/// How an answer shows a participant: the human by the name the app set beside its address
/// (MIP-4, section 10), and an agent named after its pane by what the pane is called beside the
/// pane's id. The address stays in both, so a reader knows who it is and a model still knows what
/// to put in `--to` - the id, which reaches that pane even once another goes by its name.
#[derive(Debug, Clone, Default)]
pub struct Shown {
    pub human: String,
    pub called: BTreeMap<String, String>,
}

impl Shown {
    pub fn of(msg: &crate::MsgAnswer) -> Shown {
        Shown {
            human: msg.human_name.clone(),
            called: msg.called.iter().map(|(id, name)| (id.clone(), name.clone())).collect(),
        }
    }

    pub fn name(&self, name: &str) -> String {
        if !self.human.is_empty() && is_human(name) {
            return format!("{} ({name})", self.human);
        }
        match self.called.get(name) {
            Some(called) => format!("{called} ({name})"),
            None => name.to_string(),
        }
    }
}

/// Council v1's framing, a start and an end marker per message, so a model reading several
/// knows where each begins and whose it is. `say_when_empty` prints `nothing unread` for a read
/// that found nothing, where a hook wants nothing printed at all.
pub fn entries_text(entries: &msg_answer::Entries, say_when_empty: bool, shown: &Shown) -> String {
    let mut blocks = Vec::new();
    for group in &entries.groups {
        for entry in &group.entries {
            let name = &group.group;
            let seq = entry.seq;
            blocks.push(match &entry.what {
                Some(What::Message(message)) => {
                    let to = if message.to.is_empty() {
                        String::new()
                    } else {
                        let to: Vec<String> =
                            message.to.iter().map(|name| shown.name(name)).collect();
                        format!(" -> {}", to.join(", "))
                    };
                    let answering = message.answering.as_ref().map_or(String::new(), |answering| {
                        format!(", answering #{}", answering.question)
                    });
                    let author = shown.name(&message.author);
                    // The program that posted it for its author, as MIP-10 decided it is shown, the
                    // plugin that had Muster post it, or the agent's pane that posted as the human.
                    let via = message
                        .via
                        .clone()
                        .or_else(|| message.via_plugin.clone())
                        .or_else(|| message.via_pane.as_deref().map(|pane| shown.name(pane)));
                    let author = match via {
                        Some(via) => format!("{author} via {via}"),
                        None => author,
                    };
                    let head = format!("--- {name} #{seq} | {author}{to}{answering} ---");
                    format!(
                        "{head}\n{}{}\n--- end {name} #{seq} | {author} ---",
                        message.body.trim_end_matches('\n'),
                        answers_text(name, seq, &message.answers, message.recommended.as_deref()),
                    )
                }
                Some(What::Created(by)) => {
                    format!("--- {name} #{seq} | created by {} ---", shown.name(by))
                }
                Some(What::Joined(who)) => {
                    format!("--- {name} #{seq} | {} joined ---", shown.name(who))
                }
                Some(What::Left(who)) => {
                    format!("--- {name} #{seq} | {} left ---", shown.name(who))
                }
                Some(What::Changed(changed)) => format!(
                    "--- {name} #{seq} | {} {} ---",
                    shown.name(&changed.by),
                    change_text(changed)
                ),
                None => continue,
            });
        }
    }
    if blocks.is_empty() && say_when_empty {
        blocks.push("nothing unread".to_string());
    }
    // A page that left earlier entries out is full, so its length is the count to ask again for.
    for group in &entries.groups {
        if let (true, Some(first)) = (group.earlier, group.entries.first()) {
            let page = format!(
                "--group {} --before {} --last {}",
                group.group,
                first.seq,
                group.entries.len()
            );
            blocks.push(format!(
                "earlier entries are not shown: `{}` prints the page before",
                command(LOG, &page)
            ));
        }
    }
    // A replica whose home cannot be reached may lack what was posted there since.
    for group in &entries.groups {
        if let Some(machine) = &group.behind {
            blocks.push(format!(
                "{machine} cannot be reached now, so {} may be missing messages posted since",
                group.group
            ));
        }
    }
    blocks.join("\n")
}

/// Whether a read found a message, rather than only joins, leaves and changes: a hook hands what
/// it read to a model at work, and those alone are nothing to interrupt it with.
pub fn holds_a_message(entries: &msg_answer::Entries) -> bool {
    entries
        .groups
        .iter()
        .flat_map(|group| &group.entries)
        .any(|entry| matches!(entry.what, Some(What::Message(_))))
}

/// A question's offered answers, numbered as `--answer` counts them, with the command that
/// picks one, so an agent reading it in a terminal can answer, and the one its author recommends
/// marked.
fn answers_text(group: &str, seq: u64, answers: &[String], recommended: Option<&str>) -> String {
    if answers.is_empty() {
        return String::new();
    }
    let reply = command(POST, &format!("--group {group} --answer {seq}:N"));
    let mut text = format!("\n\nAnswers (reply with `{reply}`):");
    for (at, answer) in answers.iter().enumerate() {
        let _ = write!(text, "\n{}. {answer}", at + 1);
        if recommended == Some(answer.as_str()) {
            text.push_str(" (recommended)");
        }
    }
    text
}

pub fn change_text(changed: &msg_answer::entry::Changed) -> &'static str {
    use msg_answer::entry::Change;
    match changed.change() {
        Change::SetPolicy => "set the policy",
        Change::Paused => "paused it",
        Change::Resumed => "resumed it",
        Change::Unspecified => "changed it",
    }
}
