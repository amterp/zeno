//! Zeno's documentation, inside the binary that the documentation is about.
//!
//! `zeno docs` rather than a page on a website, following `rad` and `kan`: what an agent can
//! reach without a browser is what an agent will read, and a document shipped inside the binary
//! cannot describe a version somebody is not running.
//!
//! The markdown lives in `docs/cli/`, except `configuration`, which is `docs/configuration.md`, and
//! is embedded with `include_str!`, so it is reviewed as prose in the repo and cannot be edited
//! apart from the code it describes.

/// One document, and what it is about.
#[derive(Debug, Clone, Copy)]
pub struct Topic {
    pub name: &'static str,

    /// The one line `zeno docs` lists it under.
    pub about: &'static str,

    pub text: &'static str,
}

/// Every document, in reading order rather than alphabetically: somebody working through the list
/// wants the vocabulary before the fields and the fields before the limits.
pub const TOPICS: &[Topic] = &[
    Topic {
        name: "overview",
        about: "the vocabulary, addressing a pane, finding a window, exit codes",
        text: include_str!("../../../docs/cli/overview.md"),
    },
    Topic {
        name: "window",
        about: "what `zeno window` answers, every field of it, and `zeno daemons`",
        text: include_str!("../../../docs/cli/window.md"),
    },
    Topic {
        name: "agents",
        about: "making panes, starting agents in them, and telling them what to do",
        text: include_str!("../../../docs/cli/agents.md"),
    },
    Topic {
        name: "canvas",
        about: "open, replace and read Markdown, HTML and images in canvas panes",
        text: include_str!("../../../docs/cli/canvas.md"),
    },
    Topic {
        name: "pane-types",
        about: "reading, calling and waiting on a pane by what its type declares",
        text: include_str!("../../../docs/cli/pane-types.md"),
    },
    Topic {
        name: "pane-type-guide",
        about: "writing a pane type in Lua, from an empty directory",
        text: include_str!("../../../docs/cli/pane-type-guide.md"),
    },
    Topic {
        name: "pane-programs",
        about: "writing a pane type in any language; --schema prints its messages' JSON Schema",
        text: include_str!("../../../docs/cli/pane-programs.md"),
    },
    Topic {
        name: "msg",
        about: "agents posting to each other, being woken, and the unread guard",
        text: include_str!("../../../docs/cli/msg.md"),
    },
    Topic {
        name: "schedule",
        about: "running a command later, once or by cron, and waking an agent at a set time",
        text: include_str!("../../../docs/cli/schedule.md"),
    },
    Topic {
        name: "telemetry",
        about: "what is used, by whom, and what fails, from the records Zeno keeps of its use",
        text: include_str!("../../../docs/cli/telemetry.md"),
    },
    Topic {
        name: "watch",
        about: "wake when a command or pane meets a condition",
        text: include_str!("../../../docs/cli/watch.md"),
    },
    Topic {
        name: "ui",
        about: "publish native overlay cards and press their buttons from a script",
        text: include_str!("../../../docs/cli/ui.md"),
    },
    Topic {
        name: "api",
        about: "the daemon's API, for a program rather than an agent; --schema prints it",
        text: include_str!("../../../docs/cli/api.md"),
    },
    Topic {
        name: "harnesses",
        about: "the harnesses Zeno ships, what it gets from each, and adding another",
        text: include_str!("../../../docs/cli/harnesses.md"),
    },
    Topic {
        name: "adapters",
        about: "writing a harness of your own: its directory, adapter, hooks and reports",
        text: include_str!("../../../docs/cli/adapters.md"),
    },
    Topic {
        name: "ssh",
        about: "forward ports and sockets or copy a file over an SSH link",
        text: include_str!("../../../docs/cli/ssh.md"),
    },
    Topic {
        name: "plugins",
        about: "the Lua API, checking a plugin, and running its tests without a daemon",
        text: include_str!("../../../docs/cli/plugins.md"),
    },
    Topic {
        name: "packages",
        about: "fetch harnesses, plugins and themes from a git repository, pinned to a commit",
        text: include_str!("../../../docs/cli/packages.md"),
    },
    Topic {
        name: "configuration",
        about: "every setting in config.toml, what it means, and where it applies",
        text: include_str!("../../../docs/configuration.md"),
    },
    Topic {
        name: "headless",
        about: "run Zeno with windows that are never shown, to try it where somebody is working",
        text: include_str!("../../../docs/cli/headless.md"),
    },
    Topic {
        name: "migrate",
        about: "what each release broke, and what to do about it",
        text: include_str!("../../../docs/cli/migrate.md"),
    },
    Topic {
        name: "limits",
        about: "what this surface cannot do, and what to do instead",
        text: include_str!("../../../docs/cli/limits.md"),
    },
];

/// `zeno_api.proto`, which `zeno docs api --schema` prints so that a client in any language
/// can generate its bindings from the version of the API this binary was built with.
pub const API_SCHEMA: &str = include_str!("../../../proto/zeno_api.proto");

/// The JSON Schema of the messages between Zeno and a program that powers a pane type, which
/// `zeno docs pane-programs --schema` prints.
pub const PANE_PROGRAM_SCHEMA: &str = include_str!("../../../proto/zeno_pane.schema.json");

/// What `zeno docs` prints on its own: what there is to read.
pub fn listing() -> String {
    let widest = TOPICS.iter().map(|topic| topic.name.len()).max().unwrap_or(0);
    let mut lines = vec!["Topics, for `zeno docs <topic>` or `zeno docs all`:".to_string()];
    for topic in TOPICS {
        lines.push(format!("  {:widest$}  {}", topic.name, topic.about));
    }
    lines.join("\n")
}

pub fn topic(name: &str) -> Option<&'static Topic> {
    TOPICS.iter().find(|topic| topic.name == name)
}

impl Topic {
    pub fn rendered(&self) -> String {
        if self.name == "plugins" {
            format!("{}\n\n{}", self.text.trim_end(), zeno_lua::reference::render().trim_end())
        } else {
            self.text.trim_end().to_owned()
        }
    }
}

/// Every document at once, for a caller that would rather read one thing than four.
///
/// Separated by a rule, because each document is already a markdown page with its own heading and
/// two of them run together read as one.
pub fn everything() -> String {
    TOPICS.iter().map(Topic::rendered).collect::<Vec<_>>().join("\n\n---\n\n")
}

/// What to say to somebody who named a topic that is not there.
pub fn no_such_topic(named: &str) -> String {
    format!(
        "zeno has no `{named}` documentation. There is {}, or `all` for every one of them.",
        TOPICS.iter().map(|topic| topic.name).collect::<Vec<_>>().join(", ")
    )
}
