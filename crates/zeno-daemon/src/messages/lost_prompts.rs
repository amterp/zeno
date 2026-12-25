//! A prompt that was to follow a compaction or a clear (`zeno pane clear --then`) and was given
//! up. Whoever asked was answered when the line was queued, and the agent sits idle as if it had
//! finished, so the loss is logged and the pane's parent is told.
//!
//! The parent rather than the asker, since a request through a window does not say which pane it
//! came from.

use std::sync::Arc;

use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_msg::ZenoPost;

use super::parents::{self, Parents};
use super::presence::Panes;
use super::{delivering, told};
use crate::clock::now_ms;
use crate::session::Shared;

/// Called by the doorbell's thread with no lock held.
pub(crate) fn look(shared: &Arc<Shared>, parents: &Parents) {
    if shared.messages().handing_over {
        return;
    }
    let lost = shared.lock().take_lost_prompts();
    if lost.is_empty() {
        return;
    }
    let panes = Panes::of(shared);
    for (pane, lost) in lost {
        // A parent here is told even if it has never been in a conversation.
        let parents = match panes.parent_of(&pane) {
            Some(parent) if panes.exists(parent) => vec![parent.to_string()],
            _ => parents::tells(&shared.messages().service, &panes, parents, &pane),
        };
        let why = lost.why.clause();
        log::warn(
            "daemon.compact.prompt_lost",
            fields! {
                "pane" => pane,
                "why" => why,
                "typed" => lost.typed,
                "tells" => parents.join(","),
                "impact" => if lost.typed {
                    "the prompt that was to follow a compaction or a clear was typed and not seen \
                     taken, so the agent may be at work on it or waiting with nothing to do"
                } else {
                    "the prompt that was to follow a compaction or a clear is not typed, so the \
                     agent waits at its prompt with nothing to do"
                },
                "check" => "what the pane shows, then `zeno pane send` or `zeno msg post` to give \
                            its agent the prompt again if it has not taken it",
            },
        );
        let body = if lost.typed {
            format!(
                "The prompt that was to follow a compaction or a clear in {pane} was typed, but \
                 Zeno cannot say it was taken: {why}. Its agent may be at work on it, so look \
                 with `zeno pane read --pane {pane}` before you give it the work again."
            )
        } else {
            format!(
                "The prompt that was to follow a compaction or a clear in {pane} was not typed: \
                 {why}. Its agent has not been given it. `zeno pane read --pane {pane}` shows the \
                 pane, and `zeno msg post --to {pane}` can give its agent the work."
            )
        };
        for parent in parents {
            let delivered = delivering(shared, &panes, |service| {
                service.tell_alone_as_zeno(&parent, &ZenoPost::new(&body), &panes, now_ms())
            });
            match delivered {
                Ok(delivered) => {
                    told("msg.lost_prompt.told", Some(body.len()), &delivered);
                }
                Err(reply) => log::warn(
                    "msg.lost_prompt.untold",
                    fields! {
                        "pane" => pane,
                        "parent" => parent,
                        "reason" => reply.reason,
                        "impact" => "the pane's parent does not know its helper was given nothing \
                                     to do",
                        "check" => "the reason: a store that would not write, or a handoff under \
                                    way",
                    },
                ),
            }
        }
    }
}
