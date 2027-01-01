//! Reading the type of a pane: what it declares, its fields, its lists, and what happened in it
//! (`docs/pane-types.md`, section 8). The CLI, Lua and the API all ask here.

use std::collections::BTreeSet;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use prost::Message;
use serde_json::Value as Json;
use zeno_api as api;
use zeno_api::answer::Detail;
use zeno_api::pane_request::Request;
use zeno_core::pane_type::Content;
use zeno_daemon_proto::{peer_call, peer_reply};
use zeno_lua::command::Param;
use zeno_lua::declaration::Declaration;
use zeno_rows::{Asked, From, ListSource, State};
use zeno_verbs::Reason;

use crate::api::type_events::{Woken, name_of, steps_after};
use crate::clock;
use crate::pane_history::Look;
use crate::pane_view::{JsonMap, View};
use crate::session::Shared;

/// What was read, or why nothing was.
pub(crate) type Read = Result<Detail, (Reason, String)>;

/// The longest one request waits for something to happen. Whoever waits longer asks again.
const WAIT_AT_MOST: Duration = Duration::from_mins(1);

/// How long a list may take to give its items, which can be on another machine.
pub(crate) const ITEMS_WAIT: Duration = Duration::from_secs(5);

/// How many items one request reads when it does not say.
const ITEMS: usize = 100;

/// The most that the items in one answer come to, unless the first alone is more.
const ITEMS_BYTES: usize = 4 << 20;

/// A pane's type as this daemon knows it.
pub(crate) struct Typed {
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) content: Content,
    /// None for a type that nothing here provides any more.
    pub(crate) declaration: Option<Declaration>,
    /// Why the type's code does not run in the pane, when it should.
    pub(crate) problem: Option<String>,
    /// None in a pane whose type has no code.
    pub(crate) view: Option<Arc<View>>,
}

/// The pane a request that [`read`] answers is about.
fn pane_of(asked: &Request) -> &str {
    match asked {
        Request::Describe(asked) => &asked.pane,
        Request::Get(asked) => &asked.pane,
        Request::Items(asked) => &asked.pane,
        Request::NextEvent(asked) => &asked.pane,
        _ => "",
    }
}

/// Reads from the daemon that runs the pane, this one or one linked to it. It never waits for
/// something to happen.
pub(crate) fn read(shared: &Shared, asked: &Request) -> Read {
    if let Request::Describe(api::DescribePane { r#type: Some(name), .. }) = asked {
        let typed = shared.lock().type_named(name);
        let typed =
            typed.ok_or_else(|| (Reason::Invalid, format!("no pane type is called {name}")));
        return typed.map(|typed| Detail::PaneDescription(typed.described("")));
    }
    let pane = pane_of(asked);
    if shared.lock().runs(pane) {
        return read_here(shared, asked);
    }
    let Some(reaching) = shared.api.linked.holding(pane) else {
        return Err((Reason::NoPane, format!("no pane {pane} is open")));
    };
    crate::messages::read_pane_type(shared, &reaching.peer.name, asked.clone())
}

/// What [`read`] says when this daemon holds the answer. None when it may have to wait for a disk or
/// for another machine.
pub(crate) fn read_at_once(shared: &Shared, asked: &Request) -> Option<Read> {
    let pane = pane_of(asked);
    if !shared.lock().runs(pane) {
        let is_far = shared.api.linked.holding(pane).is_some();
        return (!is_far).then(|| Err((Reason::NoPane, format!("no pane {pane} is open"))));
    }
    if let Request::Items(asked) = asked {
        let Some(typed) = shared.lock().typed(pane) else {
            return Some(Err((Reason::NoPane, format!("no pane {pane} is open"))));
        };
        // The list that was asked whether it waits is the one that is read, since the pane may be
        // drawn again meanwhile, with another list.
        return match typed.list(asked.list.as_deref()) {
            Ok((_, source)) if !source.pages_at_once() => None,
            Ok((list, source)) => {
                Some(Typed::items_of(list, source.as_ref(), asked).map(Detail::PaneItems))
            }
            Err(refused) => Some(Err(refused)),
        };
    }
    Some(read_here(shared, asked))
}

/// Answers a linked daemon's `PeerCall.read_type` from panes this daemon runs. Never forwards
/// across links.
pub(crate) fn read_for(shared: &Shared, asked: &peer_call::ReadType) -> peer_reply::Reply {
    let asked = api::PaneRequest::decode(asked.request.as_slice()).ok().and_then(|it| it.request);
    let read = match &asked {
        Some(asked) => read_here(shared, asked),
        None => Err((Reason::Cannot, "the request cannot be read".to_string())),
    };
    match read {
        Ok(detail) => {
            let answer = api::Answer { detail: Some(detail), ..api::Answer::default() };
            peer_reply::Reply::TypeRead(answer.encode_to_vec())
        }
        Err((reason, words)) => peer_reply::Reply::Refused(peer_reply::Refused {
            code: reason.as_str().to_string(),
            words,
            ..Default::default()
        }),
    }
}

fn read_here(shared: &Shared, asked: &Request) -> Read {
    let pane = pane_of(asked);
    let Some(typed) = shared.lock().typed(pane) else {
        return Err((Reason::NoPane, format!("no pane {pane} is open")));
    };
    match asked {
        Request::Describe(_) => Ok(Detail::PaneDescription(typed.described(pane))),
        Request::Get(asked) => typed.fields(asked.field.as_deref()).map(Detail::PaneFields),
        Request::Items(asked) => typed.items(asked).map(Detail::PaneItems),
        Request::NextEvent(asked) => typed.news(asked).map(Detail::PaneNews),
        _ => Err((Reason::Unsupported, "this does not read the type of a pane".to_string())),
    }
}

/// Waits until something happens in a pane that `asked` is about, at most as long as it says.
pub(crate) fn next_event(shared: &Shared, asked: api::NextPaneEvent) -> Read {
    let wait = Duration::from_millis(asked.wait_ms.into()).min(WAIT_AT_MOST);
    let deadline = clock::machine_now() + wait;
    let name = asked.name.clone();
    // Before the first look, so that nothing falls between the two.
    let waiting = shared.api.type_waits.on(&asked.pane);
    let mut asked = Request::NextEvent(asked);
    let look = |asked: &Request| match read(shared, asked)? {
        Detail::PaneNews(news) => Ok(news),
        _ => Err((Reason::Cannot, "the pane's daemon gave another answer".to_string())),
    };
    let after = match &asked {
        Request::NextEvent(asked) => asked.after.clone(),
        _ => None,
    };
    let mut news = match (look(&asked), after) {
        // Whoever has a revision to go on from waits for the link to come back.
        (Err((Reason::Unreachable, _)), Some(revision)) => {
            api::PaneNews { revision, ..api::PaneNews::default() }
        }
        (looked, _) => looked?,
    };
    while news.happened.is_none() && !news.missed {
        if let Request::NextEvent(asked) = &mut asked {
            asked.after = Some(news.revision.clone());
        }
        let look_again = match waiting.woken(deadline) {
            None => break,
            Some(Woken::Closed) => {
                return Err((Reason::NoPane, "the pane closed".to_string()));
            }
            Some(Woken::LookAgain) => true,
            Some(Woken::Told(told)) => match steps_after(&told.revision, &news.revision) {
                Some(0) => false,
                Some(1) => {
                    news.revision.clone_from(&told.revision);
                    let wanted = name.as_deref().is_none_or(|name| name_of(&told) == Some(name));
                    news.happened = wanted.then_some(told);
                    false
                }
                // The pane's daemon was started again, a field changed more than once, or events
                // were let go before anybody was told.
                None | Some(_) => true,
            },
        };
        if look_again {
            news = match look(&asked) {
                // It was reached before, so this goes on until the link is back.
                Err((Reason::Unreachable, _)) => news,
                looked => looked?,
            };
        }
    }
    Ok(Detail::PaneNews(news))
}

impl Typed {
    fn described(self, pane: &str) -> api::PaneDescription {
        let declared = self.declaration.unwrap_or_else(|| Declaration::plain(self.content));
        let params = |params: Vec<Param>| params.into_iter().map(param).collect();
        api::PaneDescription {
            pane: pane.to_string(),
            r#type: self.name,
            type_source: self.source,
            content: crate::api::panes::content(self.content).into(),
            args: params(declared.args),
            fields: params(declared.fields),
            methods: declared
                .methods
                .into_iter()
                .map(|method| api::TypeMethod { name: method.name, args: params(method.args) })
                .collect(),
            events: declared
                .events
                .into_iter()
                .map(|event| api::TypeEventKind { name: event.name, fields: params(event.fields) })
                .collect(),
            keys: declared.keys,
            problem: self.problem,
        }
    }

    fn fields(&self, field: Option<&str>) -> Result<api::PaneFields, (Reason, String)> {
        let (mut fields, revision) = self.view.as_ref().map_or_else(
            || (JsonMap::new(), None),
            |view| {
                let (fields, revision) = view.fields();
                (fields, Some(revision))
            },
        );
        if let Some(field) = field {
            let known: BTreeSet<&str> = self.field_names(&fields).collect();
            if !known.contains(field) {
                return Err(self.has_none(Reason::Invalid, "field", field, &known));
            }
            fields.retain(|name, _| name == field);
        }
        let fields = api::Value::try_from(&Json::Object(fields))
            .map_err(|why| (Reason::Cannot, format!("the fields cannot be sent: {why}")))?;
        Ok(api::PaneFields { fields: Some(fields), revision })
    }

    fn items(&self, asked: &api::ListPaneItems) -> Result<api::PaneItems, (Reason, String)> {
        let (list, source) = self.list(asked.list.as_deref())?;
        Self::items_of(list, source.as_ref(), asked)
    }

    fn items_of(
        list: String,
        source: &dyn ListSource,
        asked: &api::ListPaneItems,
    ) -> Result<api::PaneItems, (Reason, String)> {
        let shown = source.shown();
        let first = usize::try_from(asked.from).unwrap_or(usize::MAX).saturating_sub(1);
        let count = match asked.limit {
            0 => ITEMS,
            limit => usize::try_from(limit).unwrap_or(usize::MAX).min(Asked::MOST),
        };
        let filter = shown.asked.filter.clone();
        let (done, page) = mpsc::channel();
        let read = source.page(
            Asked { filter: filter.clone(), from: From::Index(first), count, ..Asked::default() },
            Box::new(move |page| {
                let _ = done.send(page);
            }),
        );
        let page = page.recv_timeout(ITEMS_WAIT).map_err(|_| {
            let why = format!("the list {list} gave no items within {ITEMS_WAIT:?}");
            (Reason::Unreachable, why)
        })?;
        drop(read);
        let page = page.map_err(|why| (Reason::Cannot, format!("the list {list}: {why}")))?;
        // A source fills its last page with items from before the one asked for, as a screen needs.
        let from = page.from.max(first.min(page.matching));
        let mut items = Vec::with_capacity(page.items.len());
        let mut bytes = 0;
        for item in page.items.iter().skip(from - page.from) {
            let item = api::Value::try_from(&item.to_json())
                .map_err(|why| (Reason::Cannot, format!("an item cannot be sent: {why}")))?;
            bytes += item.encoded_len();
            if bytes > ITEMS_BYTES && !items.is_empty() {
                break;
            }
            items.push(item);
        }
        Ok(api::PaneItems {
            list,
            from: from as u64 + 1,
            items,
            matching: page.matching as u64,
            total: page.total as u64,
            filter,
            loading: shown.state == State::Loading,
        })
    }

    /// The list called `name`, or without one the only list there is.
    fn list(&self, name: Option<&str>) -> Result<(String, Arc<dyn ListSource>), (Reason, String)> {
        let mut lists = self.view.as_ref().map(|view| view.lists()).unwrap_or_default();
        let known: BTreeSet<&str> = lists.iter().map(|(id, _)| id.as_str()).collect();
        let Some(name) = name else {
            let why = match lists.len() {
                1 => return Ok(lists.remove(0)),
                0 => "the pane shows no list".to_string(),
                _ => {
                    let known: Vec<&str> = known.into_iter().collect();
                    format!("the pane has more than one list, so name one: {}", known.join(", "))
                }
            };
            return Err((Reason::Invalid, why));
        };
        match lists.iter().find(|(id, _)| id == name) {
            Some((id, source)) => Ok((id.clone(), Arc::clone(source))),
            None => Err(self.has_none(Reason::Invalid, "list", name, &known)),
        }
    }

    fn news(&self, asked: &api::NextPaneEvent) -> Result<api::PaneNews, (Reason, String)> {
        let Some(view) = &self.view else {
            let why = format!("a pane of the type {} has no fields or events", self.name);
            return Err((Reason::Invalid, why));
        };
        let mut is_field = false;
        if let Some(name) = &asked.name {
            let (fields, _) = view.fields();
            is_field = self.field_names(&fields).any(|field| field == name);
            let events = self.declaration.iter().flat_map(|declared| &declared.events);
            let mut known: BTreeSet<&str> = events.map(|event| event.name.as_str()).collect();
            // With no declaration to say, any name may be an event's.
            if !is_field && self.declaration.is_some() && !known.contains(name.as_str()) {
                known.extend(self.field_names(&fields));
                return Err(self.has_none(Reason::Invalid, "event or field", name, &known));
            }
        }
        let quiet = |revision, missed| api::PaneNews { happened: None, missed, revision };
        Ok(match view.look(asked.after.as_deref(), asked.name.as_deref(), is_field) {
            Look::Nothing { revision } => quiet(revision, false),
            Look::Missed { revision } => quiet(revision, true),
            Look::Happened(happened) => {
                let told = happened.told_of(&asked.pane);
                let revision = told.revision.clone();
                api::PaneNews { happened: Some(told), missed: false, revision }
            }
        })
    }

    /// The fields the type declares, and any that the pane saved without.
    fn field_names<'a>(&'a self, held: &'a JsonMap) -> impl Iterator<Item = &'a str> {
        let declared = self.declaration.iter().flat_map(|declared| &declared.fields);
        declared.map(|field| field.name.as_str()).chain(held.keys().map(String::as_str))
    }

    pub(super) fn has_none(
        &self,
        reason: Reason,
        what: &str,
        name: &str,
        known: &BTreeSet<&str>,
    ) -> (Reason, String) {
        let known: Vec<&str> = known.iter().copied().collect();
        let has = if known.is_empty() {
            "it has none".to_string()
        } else {
            format!("it has {}", known.join(", "))
        };
        (reason, format!("the pane type {} has no {what} called {name}: {has}", self.name))
    }
}

fn param(param: Param) -> api::TypeParam {
    api::TypeParam {
        required: param.has_to_be_given(),
        name: param.name,
        r#type: param.kind.as_str().to_string(),
        values: param.values,
        default: param.default.as_ref().and_then(|value| api::Value::try_from(value).ok()),
        list: param.repeatable,
        help: param.help,
    }
}
