//! The verb `call`: a method of a pane's type, run by the code that runs in the pane. It ends when
//! that code says so, or is stopped.

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

use serde_json::Value as Json;
use zeno_core::diagnostics::log;
use zeno_core::fields;
use zeno_lua::command::read_params;
use zeno_lua::declaration::{Method, check_message};
use zeno_verbs::{Detail, Ending, Reason, UseId};

use super::Verbs;
use super::carry::Carried;
use crate::pane_view::{Answered, Call, CallEnd, View};
use crate::plugins::PluginClock;
use crate::session::Shared;

/// A method that has begun, for a cancel to reach.
#[derive(Debug, Clone)]
pub(super) struct Running {
    view: Weak<View>,
    id: u64,
}

impl Running {
    /// Asks the method to end early. It says itself how it ended.
    pub(super) fn cancel(&self) {
        if let Some(view) = self.view.upgrade() {
            view.cancel_call(self.id);
        }
    }
}

pub(super) fn carry(
    verbs: &Arc<Verbs>,
    shared: &Shared,
    use_id: &UseId,
    pane: &str,
    call: &Call,
) -> Carried {
    let answered = {
        let (verbs, use_id) = (Arc::clone(verbs), use_id.clone());
        move |end, revision| verbs.ended(use_id, ending_of(end, revision))
    };
    match begin(shared, pane, call, Box::new(answered)) {
        Ok(running) => Carried::Calling(running),
        Err((reason, why)) => {
            log::info(
                "verb.refused",
                fields! {
                    "verb" => "call",
                    "pane" => pane,
                    "method" => &call.method,
                    "reason" => reason.as_str(),
                    "why" => &why,
                },
            );
            Carried::Ended(Ending::refused(reason).with(Detail::Explanation { message: why }))
        }
    }
}

fn begin(
    shared: &Shared,
    pane: &str,
    call: &Call,
    answered: Answered,
) -> Result<Running, (Reason, String)> {
    no_loop(pane, &call.through)?;
    let Some(typed) = shared.lock().typed(pane) else {
        return Err((Reason::NoPane, format!("no pane {pane} is open")));
    };
    let Some(view) = &typed.view else {
        return Err(typed.has_none(Reason::NoMethod, "method", &call.method, &BTreeSet::new()));
    };
    let Some(declared) = &typed.declaration else {
        let why = typed.problem.unwrap_or_else(|| format!("nothing provides {}", typed.name));
        return Err((Reason::Cannot, why));
    };
    let Some(method) = declared.methods.iter().find(|method| method.name == call.method) else {
        let known = declared.methods.iter().map(|method| method.name.as_str()).collect();
        return Err(typed.has_none(Reason::NoMethod, "method", &call.method, &known));
    };
    let args = read_params(&method.name, &method.args, &call.args, &PluginClock::new())
        .and_then(|args| {
            check_message("What the method is given", &Json::Object(args.clone())).map(|()| args)
        })
        .map_err(|why| (Reason::Invalid, format!("{why}. {}", takes(method))))?;
    let id =
        view.call(Call { args, ..call.clone() }, answered).map_err(|why| (Reason::Cannot, why))?;
    Ok(Running { view: Arc::downgrade(view), id })
}

/// Refuses a call to a pane that waits, itself or through others, for this call to end.
fn no_loop(pane: &str, through: &[String]) -> Result<(), (Reason, String)> {
    if through.iter().any(|waiting| waiting == pane) {
        let why = format!("a method of pane {pane} led to this call, which would never end");
        return Err((Reason::CallLoop, why));
    }
    Ok(())
}

/// What a method takes, as a call gives it.
fn takes(method: &Method) -> String {
    let words = method.args.iter().map(|arg| {
        let kind =
            if arg.values.is_empty() { arg.kind.as_str().into() } else { arg.values.join("|") };
        let word = format!("{}={kind}", arg.name);
        if arg.required { word } else { format!("[{word}]") }
    });
    let words: Vec<String> = words.collect();
    if words.is_empty() {
        format!("`{}` takes no arguments", method.name)
    } else {
        format!("`{}` takes {}", method.name, words.join(" "))
    }
}

fn ending_of(end: CallEnd, revision: String) -> Ending {
    match end {
        CallEnd::Done(result) => Ending::done().with(Detail::Returned { result, revision }),
        CallEnd::Refused(message) => {
            Ending::refused(Reason::Failed).with(Detail::Explanation { message })
        }
        CallEnd::Unknown(message) => {
            Ending::unknown(Reason::Interrupted).with(Detail::Explanation { message })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_back_to_a_pane_that_waits_for_it_is_refused_however_many_are_between() {
        let refused = |pane: &str, through: &[&str]| {
            let through: Vec<String> = through.iter().map(ToString::to_string).collect();
            no_loop(pane, &through).err().map(|(reason, _)| reason)
        };
        assert_eq!(refused("list", &[]), None);
        assert_eq!(refused("viewer", &["list"]), None);
        assert_eq!(refused("list", &["list", "viewer"]), Some(Reason::CallLoop));
        assert_eq!(refused("list", &["list", "viewer", "notes"]), Some(Reason::CallLoop));
    }

    #[test]
    fn only_a_method_that_says_it_did_nothing_may_run_again_under_its_operation() {
        let end = |end| ending_of(end, "a.1".into());
        assert!(end(CallEnd::Refused("no such row".into())).did_nothing());
        assert!(end(CallEnd::Unknown("stopped".into())).is_last());
        assert!(end(CallEnd::Done(Json::Null)).is_last());
    }
}
