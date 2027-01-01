//! Which panes a plugin means: an action's `when`, and what `zeno.panes`, `zeno.watch_panes` and
//! `zeno.again` select (`docs/contracts.md`, section 5.3).

use std::borrow::Cow;

use serde_json::{Map, Value};

use crate::AgentState;
use crate::pane_type::Content;

/// The most tests one filter may hold.
pub const MOST_TESTS: usize = 16;

/// Every field a test may hold.
const FIELDS: &str = "owned, harness, state, type, content, directory, parent, helper, floating, \
                      hidden, quiet, daemon, has_decoration, tag and selection";

/// Tests, one of which has to pass.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneFilter(Vec<PaneTest>);

/// What one test asks. Everything it asks has to hold.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaneTest {
    /// The names of the types it may have.
    pub types: Option<Vec<String>>,
    pub content: Option<Content>,
    pub harness: Option<Vec<String>>,
    pub state: Option<Vec<AgentState>>,
    /// A directory the pane's is, or is under.
    pub directory: Option<String>,
    /// Whether the plugin's own daemon runs the pane.
    pub owned: Option<bool>,
    /// The machine that runs it: `local` for the workstation, `remote` for any other, or a name.
    pub daemon: Option<String>,
    /// The id of the pane it is a helper of.
    pub parent: Option<String>,
    /// Whether it is a helper of any pane.
    pub helper: Option<bool>,
    pub floating: Option<bool>,
    pub hidden: Option<bool>,
    pub quiet: Option<bool>,
    pub has_decoration: Option<String>,
    /// A tag any plugin set on it.
    pub tag: Option<String>,
    /// Whether text is selected in it, which only a window knows.
    pub selection: Option<bool>,
}

/// What a filter is held against. A fact with no answer, as every fact about a pane is over a
/// tab's menu, passes no test that asks for it.
pub trait FilterSubject {
    /// The name of its type.
    fn pane_type(&self) -> Option<&str>;
    fn content(&self) -> Option<Content>;
    fn harness(&self) -> Option<&str>;
    fn state(&self) -> Option<AgentState>;
    fn directory(&self) -> Option<&str>;
    fn owned(&self) -> bool;
    fn on_workstation(&self) -> bool;
    fn runs_on(&self, daemon: &str) -> bool;
    /// The pane it is a helper of, or an inner none for a pane that is no helper.
    fn parent(&self) -> Option<Option<&str>>;
    fn floating(&self) -> Option<bool>;
    fn hidden(&self) -> Option<bool>;
    fn quiet(&self) -> Option<bool>;
    fn has_decoration(&self, key: &str) -> bool;
    fn has_tag(&self, name: &str) -> bool;
    fn selection(&self) -> Option<bool>;
    /// What a `~` at the start of a directory asked for stands for, while it is not yet known to
    /// the filter itself (`PaneFilter::at_home`).
    fn home(&self) -> Option<&str> {
        None
    }
}

/// Every pane.
impl Default for PaneFilter {
    fn default() -> Self {
        PaneFilter(vec![PaneTest::default()])
    }
}

impl From<PaneTest> for PaneFilter {
    fn from(test: PaneTest) -> Self {
        PaneFilter(vec![test])
    }
}

impl PaneFilter {
    /// Reads a table, or a list of tables any of which may match. `what` names the call, for the
    /// error. An empty table is every pane.
    pub fn parse(what: &str, given: &Value) -> Result<PaneFilter, String> {
        match given {
            Value::Null => Ok(PaneFilter::default()),
            Value::Object(fields) => Ok(parse_test(what, fields)?.into()),
            // An empty Lua table reads as an empty list.
            Value::Array(tests) if tests.is_empty() => Ok(PaneFilter::default()),
            Value::Array(tests) if tests.len() > MOST_TESTS => {
                Err(format!("{what}: a list may hold {MOST_TESTS} tables of filters"))
            }
            Value::Array(tests) => {
                let read = |test: &Value| match test {
                    Value::Object(fields) => parse_test(what, fields),
                    Value::Array(empty) if empty.is_empty() => Ok(PaneTest::default()),
                    _ => Err(format!("{what}: each of a list must be a table of filters")),
                };
                let tests = tests.iter().map(read).collect::<Result<Vec<_>, _>>()?;
                Ok(PaneFilter::any_of(tests).unwrap_or_default())
            }
            _ => Err(format!("{what}: expected a table of filters, or a list of them")),
        }
    }

    /// A filter for a reader that sees panes and no window, such as `zeno.panes`.
    pub fn parse_without_window(what: &str, given: &Value) -> Result<PaneFilter, String> {
        let filter = Self::parse(what, given)?;
        if filter.0.iter().any(|test| test.selection.is_some()) {
            return Err(format!(
                "{what}: `selection` is only for an action's `when`, since only a window knows \
                 what is selected in it"
            ));
        }
        Ok(filter)
    }

    /// Whether any of its tests asks for text to be selected.
    pub fn asks_for_selection(&self) -> bool {
        self.0.iter().any(|test| test.selection == Some(true))
    }

    /// None for no tests, which nothing could pass.
    pub fn any_of(tests: Vec<PaneTest>) -> Option<PaneFilter> {
        (!tests.is_empty()).then_some(PaneFilter(tests))
    }

    pub fn tests(&self) -> &[PaneTest] {
        &self.0
    }

    pub fn into_tests(self) -> Vec<PaneTest> {
        self.0
    }

    /// Writes `home` where a directory starts with `~`, for a reader on another machine.
    #[must_use]
    pub fn at_home(mut self, home: &str) -> PaneFilter {
        for directory in self.0.iter_mut().filter_map(|test| test.directory.as_mut()) {
            *directory = from_home(directory, home).into_owned();
        }
        self
    }

    pub fn matches(&self, subject: &impl FilterSubject) -> bool {
        self.0.iter().any(|test| test.passes(subject))
    }
}

impl PaneTest {
    fn passes(&self, subject: &impl FilterSubject) -> bool {
        fn is<T: PartialEq>(asked: Option<T>, held: impl FnOnce() -> Option<T>) -> bool {
            asked.is_none_or(|asked| held() == Some(asked))
        }
        fn among(asked: Option<&Vec<String>>, held: impl FnOnce() -> Option<String>) -> bool {
            asked.is_none_or(|asked| held().is_some_and(|held| asked.contains(&held)))
        }
        among(self.types.as_ref(), || subject.pane_type().map(str::to_string))
            && is(self.content, || subject.content())
            && among(self.harness.as_ref(), || subject.harness().map(str::to_string))
            && self
                .state
                .as_ref()
                .is_none_or(|asked| subject.state().is_some_and(|held| asked.contains(&held)))
            && self.directory.as_deref().is_none_or(|asked| {
                let asked = subject.home().map_or(asked.into(), |home| from_home(asked, home));
                subject.directory().is_some_and(|held| !held.is_empty() && is_under(held, &asked))
            })
            && self.owned.is_none_or(|asked| subject.owned() == asked)
            && self.daemon.as_deref().is_none_or(|name| match name {
                "local" => subject.on_workstation(),
                "remote" => !subject.on_workstation(),
                name => subject.runs_on(name),
            })
            && self.parent.as_deref().is_none_or(|asked| subject.parent() == Some(Some(asked)))
            && is(self.helper, || subject.parent().map(|parent| parent.is_some()))
            && is(self.floating, || subject.floating())
            && is(self.hidden, || subject.hidden())
            && is(self.quiet, || subject.quiet())
            && self.has_decoration.as_deref().is_none_or(|key| subject.has_decoration(key))
            && self.tag.as_deref().is_none_or(|name| subject.has_tag(name))
            && is(self.selection, || subject.selection())
    }
}

fn from_home<'a>(directory: &'a str, home: &str) -> Cow<'a, str> {
    match directory.strip_prefix('~') {
        Some(below) if below.is_empty() || below.starts_with('/') => {
            format!("{}{below}", home.trim_end_matches('/')).into()
        }
        _ => directory.into(),
    }
}

fn is_under(directory: &str, asked: &str) -> bool {
    let asked = asked.strip_suffix('/').unwrap_or(asked);
    directory.strip_prefix(asked).is_some_and(|below| below.is_empty() || below.starts_with('/'))
}

fn parse_test(what: &str, fields: &Map<String, Value>) -> Result<PaneTest, String> {
    let mut test = PaneTest::default();
    for (name, value) in fields {
        let word = || match value {
            Value::String(given) => Ok(Some(given.clone())),
            _ => Err(format!("{what}: the filter `{name}` must be a string, and is {value}")),
        };
        let flag = || match value {
            Value::Bool(flag) => Ok(Some(*flag)),
            _ => Err(format!("{what}: the filter `{name}` must be true or false, and is {value}")),
        };
        let list = || words(what, name, value);
        match name.as_str() {
            "owned" => test.owned = flag()?,
            "harness" => test.harness = Some(list()?.into_iter().map(str::to_string).collect()),
            "state" => {
                let states = list()?.into_iter().map(|word| state(what, word));
                test.state = Some(states.collect::<Result<_, _>>()?);
            }
            "type" => test.types = Some(list()?.into_iter().map(str::to_string).collect()),
            "content" => {
                let given = word()?.unwrap_or_default();
                let content = Content::parse(&given).ok_or_else(|| {
                    format!(
                        "{what}: `{given}` is not something a pane holds. A pane's content is \
                         shell, rows, web or conversation"
                    )
                })?;
                test.content = Some(content);
            }
            "kind" => {
                return Err(format!(
                    "{what}: `kind` is no longer a filter. Use `type` for the name of a pane's \
                     type, such as terminal or canvas, or `content` for what it holds: shell, \
                     rows, web or conversation"
                ));
            }
            "parent" => test.parent = word()?,
            "helper" => test.helper = flag()?,
            "directory" => test.directory = word()?,
            "floating" => test.floating = flag()?,
            "hidden" => test.hidden = flag()?,
            "quiet" => test.quiet = flag()?,
            "daemon" => test.daemon = word()?,
            "has_decoration" => test.has_decoration = word()?,
            "tag" => test.tag = word()?,
            "selection" => test.selection = flag()?,
            other => {
                return Err(format!("{what}: `{other}` is not a filter. The filters are {FIELDS}"));
            }
        }
    }
    Ok(test)
}

fn state(what: &str, word: &str) -> Result<AgentState, String> {
    AgentState::ALL.into_iter().find(|state| state.as_str() == word).ok_or_else(|| {
        let known = AgentState::ALL.map(AgentState::as_str).join(", ");
        format!("{what}: `{word}` is not a state a pane can be in. The states are {known}")
    })
}

/// One word, or a list of them.
fn words<'a>(what: &str, name: &str, value: &'a Value) -> Result<Vec<&'a str>, String> {
    let words = match value {
        Value::String(word) => return Ok(vec![word]),
        // An empty Lua table may read as either.
        Value::Object(none) if none.is_empty() => return Ok(Vec::new()),
        Value::Array(words) => words.iter().map(Value::as_str).collect::<Option<Vec<_>>>(),
        _ => None,
    };
    words.ok_or_else(|| {
        format!("{what}: the filter `{name}` must be a string or a list of strings, and is {value}")
    })
}
