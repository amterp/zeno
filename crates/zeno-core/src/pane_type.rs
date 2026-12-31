//! What a pane holds, and the type it was made with (`docs/pane-types.md`, section 3).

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
}
