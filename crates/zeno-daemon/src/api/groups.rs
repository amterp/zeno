//! `msg.group_new` to `msg.resume`: a program making and changing message groups, as the human or
//! the participant it names. Each is the verb a plugin calls, held to the group's `membership` as
//! the same change through `zeno msg` is.

use api::msg_request::Request as Asked;
use zeno_api as api;
use zeno_lua::group_change::GroupChange;
use zeno_lua::host::{Guards, Intent};
use zeno_msg::{Delivery, HUMAN, PolicyFields};

use super::{Caller, NO_SUCH_REQUEST, intents, refused};
use crate::session::Shared;

pub(super) fn change(shared: &Shared, caller: &Caller, correlation: String, asked: Asked) {
    let (operation, group, author, change) = match asked {
        Asked::GroupNew(new) => {
            let api::GroupNew { operation, group, r#as, members, policy, fields, paused } = new;
            let change = if operation.is_empty() {
                Err("a new group needs an operation id, which makes asking again safe; nothing was \
                     made"
                    .to_string())
            } else {
                policy_fields(policy, &fields).map(|mut policy| {
                    policy.paused = paused.then_some(true);
                    GroupChange::New { members, policy }
                })
            };
            (operation, group, r#as, change)
        }
        Asked::GroupSet(set) => {
            let api::GroupSet { operation, group, r#as, policy, fields } = set;
            let change = if fields.is_empty() {
                Err("`fields` names no field of the policy to change; nothing was changed"
                    .to_string())
            } else {
                policy_fields(policy, &fields).map(|policy| GroupChange::Set { policy })
            };
            (operation, group, r#as, change)
        }
        Asked::GroupAdd(api::GroupAdd { operation, group, r#as, members }) => {
            let change = named(members).map(|members| GroupChange::Add { members });
            (operation, group, r#as, change)
        }
        Asked::GroupRemove(api::GroupRemove { operation, group, r#as, members }) => {
            let change = named(members).map(|members| GroupChange::Remove { members });
            (operation, group, r#as, change)
        }
        Asked::GroupDelete(api::GroupDelete { operation, group, r#as }) => {
            (operation, group, r#as, Ok(GroupChange::Delete))
        }
        Asked::Pause(api::PauseGroup { operation, group, r#as }) => {
            (operation, group, r#as, Ok(GroupChange::Pause))
        }
        Asked::Resume(api::ResumeGroup { operation, group, r#as }) => {
            (operation, group, r#as, Ok(GroupChange::Resume))
        }
        Asked::History(_) | Asked::Post(_) | Asked::Ack(_) | Asked::Ring(_) => {
            let answer = refused(correlation, api::Refusal::Unsupported, NO_SUCH_REQUEST);
            return shared.api.answer(caller.connection, answer);
        }
    };
    let author = if author.is_empty() { HUMAN.to_string() } else { author };
    let guards = Guards::default();
    let intent =
        change.map(|change| Intent::Group { group, change, program: Some(author), guards });
    intents::under_operation(shared, caller, correlation, &operation, intent);
}

fn named(members: Vec<String>) -> Result<Vec<String>, String> {
    if members.is_empty() {
        return Err("`members` names nobody; nothing was changed".to_string());
    }
    Ok(members)
}

/// The fields of `policy` that `only` names.
fn policy_fields(policy: Option<api::Policy>, only: &[String]) -> Result<PolicyFields, String> {
    if only.is_empty() && policy.is_some() {
        return Err("`fields` does not say which fields of `policy` to take; nothing was changed"
            .to_string());
    }
    let policy = policy.unwrap_or_default();
    let table = |table: &std::collections::HashMap<String, api::Names>| {
        table.iter().map(|(author, names)| (author.clone(), names.names.clone())).collect()
    };
    let mut fields = PolicyFields::default();
    for field in only {
        match field.as_str() {
            "ring" => fields.ring = Some(table(&policy.ring)),
            "allow" => fields.allow = Some(table(&policy.allow)),
            "membership" => fields.membership = Some(policy.membership.clone()),
            // Absent lets any author ask, as the message says.
            "may_override" => {
                let names = policy.may_override.as_ref().map(|names| names.names.clone());
                fields.may_override = Some(names.unwrap_or_else(|| vec!["*".to_string()]));
            }
            "delivery" => {
                fields.delivery = Some(match policy.delivery() {
                    api::Delivery::Now => Delivery::Now,
                    api::Delivery::WhenIdle => Delivery::WhenIdle,
                    api::Delivery::Unspecified => {
                        return Err("`delivery` is named in `fields` and not given; nothing was \
                                    changed"
                            .to_string());
                    }
                });
            }
            other => {
                return Err(format!(
                    "`fields` names `{other}`, which is no field of a policy; nothing was changed"
                ));
            }
        }
    }
    Ok(fields)
}
