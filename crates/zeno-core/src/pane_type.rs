//! What a pane holds, and the type it was made with (`docs/pane-types.md`, section 3).

/// What a pane's type adds to it, as its daemon says. Nothing for a type Zeno ships.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeFacts {
    /// The chords it takes before the pane's program.
    pub keys: Vec<String>,
    pub notice: Option<TypeNotice>,
    /// Whether the type has code that can be started again.
    pub restarts: bool,
}

/// What a pane's type says in the pane's header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeNotice {
    pub text: String,
    /// The type is broken or missing, rather than telling the person something itself.
    pub fault: bool,
}

/// What a pane holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Content {
    /// A program in the pane's shell, on the terminal grid.
    Shell,
    /// Rows a type gives Zeno, drawn on the terminal grid.
    Rows,
    /// A document or a page, in a web view.
    Web,
    /// A group's conversation, which only Zeno draws.
    Conversation,
}

impl Content {
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Shell, Self::Rows, Self::Web, Self::Conversation]
            .into_iter()
            .find(|content| content.as_str() == name)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Content::Shell => "shell",
            Content::Rows => "rows",
            Content::Web => "web",
            Content::Conversation => "conversation",
        }
    }

    /// The type Zeno ships for it, which for rows is none.
    pub fn builtin_type(self) -> Option<PaneType> {
        let name = match self {
            Content::Shell => "terminal",
            Content::Web => "canvas",
            Content::Conversation => "conversation",
            Content::Rows => return None,
        };
        Some(PaneType { name: name.to_string(), source: PaneType::BUILTIN.to_string() })
    }
}

/// The type a pane was made with, by name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneType {
    /// `terminal`, or a plugin's name and the type's: `files.browser`.
    pub name: String,
    /// Where it came from, which tells apart two of one name.
    pub source: String,
}

impl PaneType {
    /// The source of a type Zeno ships.
    pub const BUILTIN: &str = "builtin";

    /// Why nobody can wait for the agent state of a pane that runs no program. `why` says what the
    /// pane holds, and `address` is what a command calls it. A plugin's type may tell of something
    /// to wait for instead, and one that Zeno ships does not.
    pub fn no_state(source: Option<&str>, why: String, address: &str) -> String {
        if source.is_none_or(|source| source == Self::BUILTIN) {
            return why;
        }
        format!(
            "{why}, so it has no state to wait for. `zeno pane next-event {address}` waits for what \
             its type tells"
        )
    }
}
