//! Reading a message, with errors that say where in it something is wrong.

#![expect(clippy::needless_pass_by_value, reason = "what reads a part is given the part")]

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::fmt::{self, Display};

use serde_json::Value as Json;
use zeno_rows::JsonMap;

/// The names in messages that Zeno does not know, each by where it was, such as `pieces[].colour`.
#[derive(Debug, Default)]
pub(crate) struct Unknown(RefCell<BTreeSet<String>>);

impl Unknown {
    pub(crate) fn note(&self, name: String) {
        self.0.borrow_mut().insert(name);
    }

    pub(crate) fn take(&self) -> BTreeSet<String> {
        self.0.take()
    }
}

/// Where in a message a value is.
#[derive(Clone, Copy)]
pub(crate) enum At<'a> {
    Message(&'a Unknown),
    Part(&'a At<'a>, &'a str),
    Item(&'a At<'a>, usize),
}

impl At<'_> {
    fn unknown(&self) -> &Unknown {
        match self {
            At::Message(unknown) => unknown,
            At::Part(above, _) | At::Item(above, _) => above.unknown(),
        }
    }

    /// Says that what is here is not what it should be. The text of a string is left out, since
    /// errors are logged.
    pub(crate) fn wants<T>(&self, wanted: &str, given: &Json) -> Result<T, String> {
        let given = match given {
            Json::Null | Json::Bool(_) | Json::Number(_) => given.to_string(),
            Json::String(_) => "a string".to_string(),
            Json::Array(_) => "a list".to_string(),
            Json::Object(_) => "an object".to_string(),
        };
        Err(format!("`{self}` takes {wanted}, and was given {given}"))
    }

    /// The same path without positions.
    fn shape(&self) -> String {
        match self {
            At::Message(_) => String::new(),
            At::Part(At::Message(_), name) => (*name).to_string(),
            At::Part(above, name) => format!("{}.{name}", above.shape()),
            At::Item(above, _) => format!("{}[]", above.shape()),
        }
    }
}

impl Display for At<'_> {
    fn fmt(&self, to: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            At::Message(_) => to.write_str("message"),
            At::Part(At::Message(_), name) => to.write_str(name),
            At::Part(above, name) => write!(to, "{above}.{name}"),
            At::Item(above, index) => write!(to, "{above}[{index}]"),
        }
    }
}

/// An object that is being read. What is left of it in the end is what Zeno does not know.
pub(crate) struct Parts<'a> {
    pub(crate) at: &'a At<'a>,
    left: JsonMap,
}

impl<'a> Parts<'a> {
    pub(crate) fn of(at: &'a At<'a>, value: Json) -> Result<Parts<'a>, String> {
        match value {
            Json::Object(left) => Ok(Parts { at, left }),
            other => at.wants("an object", &other),
        }
    }

    pub(crate) fn may<T>(
        &mut self,
        name: &str,
        read: impl FnOnce(&At<'_>, Json) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        let Some(value) = self.left.remove(name) else { return Ok(None) };
        read(&At::Part(self.at, name), value).map(Some)
    }

    pub(crate) fn must<T>(
        &mut self,
        name: &str,
        read: impl FnOnce(&At<'_>, Json) -> Result<T, String>,
    ) -> Result<T, String> {
        self.may(name, read)?.ok_or_else(|| format!("`{}` is missing", At::Part(self.at, name)))
    }

    /// Exactly one of the parts with these names is there.
    pub(crate) fn one_of(&self, names: &[&str]) -> Result<(), String> {
        if names.iter().filter(|name| self.left.contains_key(**name)).count() == 1 {
            return Ok(());
        }
        let names = names.iter().map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ");
        Err(format!("`{}` has exactly one of {names}", self.at))
    }

    pub(crate) fn end(self) {
        for name in self.left.keys() {
            self.at.unknown().note(At::Part(self.at, name).shape());
        }
    }
}

pub(crate) fn text(at: &At<'_>, value: Json) -> Result<String, String> {
    match value {
        Json::String(text) => Ok(text),
        other => at.wants("a string", &other),
    }
}

pub(crate) fn flag(at: &At<'_>, value: Json) -> Result<bool, String> {
    value.as_bool().map_or_else(|| at.wants("true or false", &value), Ok)
}

/// The number of a message, which start at 1.
pub(crate) fn seq(at: &At<'_>, value: Json) -> Result<u64, String> {
    let number = value.as_u64().filter(|number| *number > 0);
    number.map_or_else(|| at.wants("the `seq` of a message", &value), Ok)
}

pub(crate) fn whole(at: &At<'_>, value: Json) -> Result<u64, String> {
    value.as_u64().map_or_else(|| at.wants("a whole number from 0", &value), Ok)
}

pub(crate) fn count(at: &At<'_>, value: Json) -> Result<usize, String> {
    whole(at, value).map(|count| usize::try_from(count).unwrap_or(usize::MAX))
}

/// A number of cells. No pane has as many as fit in a `u16`, so more of them say the same.
pub(crate) fn cells(at: &At<'_>, value: Json) -> Result<u16, String> {
    whole(at, value).map(|cells| u16::try_from(cells).unwrap_or(u16::MAX))
}

pub(crate) fn map(at: &At<'_>, value: Json) -> Result<JsonMap, String> {
    match value {
        Json::Object(map) => Ok(map),
        other => at.wants("an object", &other),
    }
}

#[expect(clippy::unnecessary_wraps, reason = "it reads a part, as the others here do")]
pub(crate) fn any(_: &At<'_>, value: Json) -> Result<Json, String> {
    Ok(value)
}

/// Reads a list with `each` for its items.
pub(crate) fn many<T>(
    each: impl Fn(&At<'_>, Json) -> Result<T, String>,
) -> impl FnOnce(&At<'_>, Json) -> Result<Vec<T>, String> {
    move |at, value| match value {
        Json::Array(items) => {
            let items = items.into_iter().enumerate();
            items.map(|(index, item)| each(&At::Item(at, index), item)).collect()
        }
        other => at.wants("a list", &other),
    }
}

/// Reads one of a few words as what it stands for.
pub(crate) fn word<T: Copy>(
    words: &[(&str, T)],
) -> impl FnOnce(&At<'_>, Json) -> Result<T, String> {
    move |at, value| {
        let found = words.iter().find(|(word, _)| value.as_str() == Some(*word));
        found.map(|(_, stands_for)| *stands_for).ok_or_else(|| {
            let words = words.iter().map(|(word, _)| format!("`{word}`")).collect::<Vec<_>>();
            format!("`{at}` is one of {}", words.join(", "))
        })
    }
}
