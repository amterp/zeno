//! `zeno msg`: agents posting to each other through the daemon on this machine (MIP-4, Fencil:
//! zeno-msg-cli-namespace).
//!
//! These verbs talk to zeno-daemon directly rather than to a window, because messaging has to
//! work with no window open - a Claude session in a plain terminal takes part the same way as
//! one in a pane. Their names come from `zeno_daemon_proto::messaging`, which the daemon's
//! wakes and refusals read too, so a rename is one edit there.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use zeno_daemon_proto::messaging::{
    self as spelling, ACK, CLOSE, GROUP, GROUPS, JOIN, LEAVE, LOG, OPEN, PAUSE, POST, READ, RESUME,
    WAIT, WHO,
};
use zeno_daemon_proto::msg_answer::{self, Answer, Until, entry::What};
use zeno_daemon_proto::msg_request::{self, Request as Asked};
use zeno_daemon_proto::reading::{self, Shown, change_text};
use zeno_daemon_proto::{self as proto, ConnectionKind, request::Service};

use zeno_core::posting::{self, is_human};
use zeno_core::sentence::ended;

use crate::args::{Failure, TextSource};
use crate::daemon::MayStart;
use crate::environment;
use crate::{Trouble, daemon};

pub use crate::daemon::SOCKET as DAEMON_SOCKET;

/// What `zeno msg --help` says before the verbs: the protocol an agent follows.
pub const PROTOCOL: &str = "\
Agents post messages to groups through the zeno-daemon on this machine, and are woken when a \
message arrives for them - nobody waits in a loop.

Join a group, post, and end your turn. When a message arrives for you, you are told in one line \
how many wait and from whom, and the command that reads them: run `zeno msg read`. Reading \
moves your place, so a message is read once.

A post is refused while you have unread messages in that group: read, then post again. This \
keeps you from answering a conversation you have not seen. The human is not held to it.

An unaddressed post wakes every member of its group but you. With `--group`, `--to NAME` chooses \
who wakes, and the whole group can read it. With no `--group`, an addressed post goes to a \
conversation containing only you and the people you named, creating one if needed.

A post reaches an agent in a pane at once, while it works too: its hooks hand it over at its \
next tool call, or it is typed into its prompt for the turn it is running. `--when-idle` waits \
until the agent is idle instead, for what can wait for it to finish; a group's policy may make \
that its default, and `--now` then reaches an agent at work. `--no-reply` says you want no answer, as \"stand by\" does: it wakes \
as usual, and a helper of yours that reads it and stops is not reported as idle without posting.

Who you are: `--as NAME` if given, else the session you run in, by the wake socket its harness \
declares (the variable named by `[wake_socket] environment` in its `adapter.toml`; `zeno docs \
adapters`), else the agent in the pane you run in (from $ZENO_PANE), else you are the human. \
A session that never joined under a name is named after its working directory. If $ZENO_PANE names a closed pane or one this daemon \
does not know, a request that does not say who it is from (--as, or join --name) is refused rather \
than taken as the person's. So is one from under an agent that none of \
these identifies.

A message to @human notifies the person at the Zeno window, and choosing the notification \
shows the group's conversation in the window, as `zeno msg open --group G` does. On a machine \
that window reaches over ssh, @human is the same person, whose messages are kept where the app \
runs.

A Claude Code session started with --dangerously-skip-permissions holds a wake for approval \
unless it was also started with --settings '{\"crossSessionInbound\":\"accept\"}'.

A group convened with a policy decides whom an unaddressed post wakes, whom you may address, \
when a post reaches its recipients and who may post against that, and who may add or remove \
members, you included; a refusal says what it \
allows. `zeno msg groups` \
shows each group's policy.

Do not run `zeno msg wait` in the foreground: it blocks until a message arrives, which is the \
loop this exists to remove. It is for hooks and scripts.

`zeno docs msg` is the full reference.";

/// Who is asking, when it is not the session this runs in.
#[derive(Debug, Args)]
pub struct Identity {
    /// Act as this participant rather than the session this runs in
    #[arg(long = "as", value_name = "NAME", global = true)]
    pub as_name: Option<String>,
    /// The harness this session runs, by id: for its hooks, to say which socket in its
    /// environment is its own wake socket when a session started inside another's has both
    #[arg(long, value_name = "ID", global = true)]
    pub harness: Option<String>,
}

#[derive(Debug, Subcommand)]
pub enum Verb {
    /// Take part: register under a name, and join a group, creating it if it does not exist
    #[command(name = JOIN)]
    Join {
        /// The name to take part under; a gone participant's name is taken over with its place
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// The group to join
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
    },

    /// Leave a group, or with no --group stop taking part at all
    #[command(name = LEAVE)]
    Leave {
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
    },

    /// Who takes part, and whether each is still there
    #[command(name = WHO)]
    Who {
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
    },

    /// Post a message, waking whom it is for
    #[command(name = POST)]
    Post {
        /// The group to post to. Without it, an addressed post uses a conversation of exactly
        /// you and the named recipients
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
        /// Whom the message is for, comma-separated; everyone else in the group can still read it
        #[arg(long, value_name = "NAMES", value_delimiter = ',', value_parser = crate::args::reference)]
        to: Vec<String>,
        /// Post this file's contents
        #[arg(long, value_name = "PATH", conflicts_with = "text")]
        file: Option<String>,
        /// Reach agents in panes at once, while they work too, in a group that delivers once
        /// they are idle
        #[arg(long, conflicts_with = "when_idle")]
        now: bool,
        /// Reach agents in panes once they are idle, in a group that delivers at once
        #[arg(long)]
        when_idle: bool,
        /// Ask for no reply, as "stand by" or "nothing further" does: it wakes whom it is for as
        /// usual, but a helper that reads it and stops is not reported as idle without posting
        #[arg(long)]
        no_reply: bool,
        /// An answer to offer, which makes the post a question; repeat it for each, at most six
        #[arg(long = "option", value_name = "ANSWER", conflicts_with = "answer")]
        options: Vec<String>,
        /// Mark the Nth --option, numbered from 1, as the answer you recommend; it is drawn
        /// apart, and any answer may still be picked
        #[arg(long, value_name = "N", requires = "options")]
        recommend: Option<usize>,
        /// Answer question Q in --group with its Nth offered answer, as `read` and `log` number
        /// them, the message, if any, going with it as a note; or with Q alone, in the message's
        /// own words. --to defaults to who asked
        #[arg(long, value_name = "Q[:N]", requires = "group", value_parser = pick)]
        answer: Option<Pick>,
        /// The message, or `-` to read it from stdin. Flags may follow it; a word of the message
        /// that looks like a flag needs `--` before the message, or --file
        #[arg(value_name = "TEXT", num_args = 0..)]
        text: Vec<String>,
    },

    /// Print your unread messages and move your place past them
    #[command(name = READ)]
    Read {
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
        /// Print nothing when nothing is unread, for a hook to run after every tool call
        #[arg(long)]
        if_unread: bool,
    },

    /// Mark the human's messages in a group read through message N, and no further: what came
    /// after stays unread. For a program that showed the human those messages elsewhere
    #[command(name = ACK)]
    Ack {
        #[arg(value_name = "GROUP")]
        group: String,
        /// The number of the last message the human was shown; a place already past it stays
        #[arg(long, value_name = "N")]
        through: u64,
    },

    /// Print a group's log, moving nothing
    #[command(name = LOG)]
    Log {
        #[arg(long, value_name = "GROUP")]
        group: String,
        /// Only entries after this number
        #[arg(long, value_name = "N", default_value_t = 0)]
        since: u64,
        /// Only the newest this many entries; with --follow, then each as it lands
        #[arg(long, value_name = "COUNT", value_parser = clap::value_parser!(u32).range(1..))]
        last: Option<u32>,
        /// Only entries before this number, for the page before the oldest one printed
        #[arg(long, value_name = "N", conflicts_with = "follow")]
        before: Option<u64>,
        /// Keep printing entries as they land, until interrupted; with --json, one line each
        #[arg(long)]
        follow: bool,
    },

    /// Block until a message that would wake you is unread, then print what a wake would say
    #[command(name = WAIT)]
    Wait {
        #[arg(long, value_name = "GROUP")]
        group: Option<String>,
        /// Give up after this many seconds, exiting 5
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u32>,
    },

    /// Every group, with its members and whether it is paused
    #[command(name = GROUPS)]
    Groups,

    /// Make a group with a policy, change its policy, add and remove its members, or delete it
    #[command(name = GROUP, subcommand)]
    Group(GroupVerb),

    /// Pause a group: its posts are kept and wake nobody but the human until it is resumed
    #[command(name = PAUSE)]
    Pause {
        #[arg(value_name = "GROUP")]
        group: String,
    },

    /// Resume a paused group, waking each member once for what it has unread
    #[command(name = RESUME)]
    Resume {
        #[arg(value_name = "GROUP")]
        group: String,
    },

    /// Open or focus a group's conversation pane and print its callsign
    #[command(name = OPEN)]
    Open {
        #[arg(long, value_name = "GROUP")]
        group: String,
        #[command(flatten)]
        placement: crate::args::NewPlacement,
    },

    /// Close a conversation pane: the named group's, the named pane's, or the focused one
    #[command(name = CLOSE)]
    Close {
        /// The group whose conversation pane to close
        #[arg(value_name = "GROUP", value_parser = crate::args::reference, conflicts_with = "pane")]
        group: Option<String>,
        /// The conversation pane to close, by callsign or id
        #[arg(long, value_name = "REF", value_parser = crate::args::reference)]
        pane: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum GroupVerb {
    /// Make a group, and join it as its first member
    New {
        #[arg(value_name = "GROUP")]
        group: String,
        /// A policy file (TOML: ring, allow, membership, may_override, delivery, paused); the default lets anyone do anything
        #[arg(long, value_name = "PATH")]
        policy: Option<String>,
    },
    /// Replace a group's ring, allow, membership, may_override and delivery with a file's; `pause` and `resume` change
    /// whether it is paused
    Set {
        #[arg(value_name = "GROUP")]
        group: String,
        #[arg(long, value_name = "PATH")]
        policy: String,
    },
    /// Add members: participants' names, or panes'
    Add {
        #[arg(value_name = "GROUP")]
        group: String,
        #[arg(value_name = "NAME", required = true)]
        names: Vec<String>,
    },
    /// Remove members
    Remove {
        #[arg(value_name = "GROUP")]
        group: String,
        #[arg(value_name = "NAME", required = true)]
        names: Vec<String>,
    },
    /// Delete a group and its log, letting every member go; unread messages go with it
    Delete {
        #[arg(value_name = "GROUP")]
        group: String,
    },
}

/// A `msg` request as the command line gives it, before anything is read from disk.
#[derive(Debug)]
pub struct Messaging {
    pub request: proto::MsgRequest,
    /// Where a post's body comes from when it is not on the command line.
    pub body_from: Option<TextSource>,
    /// The policy file a group is made with or set to, read when the request is sent.
    pub policy_from: Option<String>,
    pub if_unread: bool,
    /// A log to keep printing as it grows, rather than answer once.
    pub follow: bool,
    /// The offered answer a post picks, looked up in its question when the request is sent.
    pub answer: Option<Pick>,
}

/// A reply's pick as `--answer` spells it: the question's number, and which of its offered
/// answers, counted from 1 as `read` and `log` number them. No answer is an answer in the
/// message's own words.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    pub question: u64,
    pub answer: Option<usize>,
}

fn pick(text: &str) -> Result<Pick, String> {
    let parsed = match text.split_once(':') {
        Some((question, answer)) => {
            answer.parse().ok().filter(|answer| *answer > 0).and_then(|answer| {
                Some(Pick { question: question.parse().ok()?, answer: Some(answer) })
            })
        }
        None => text.parse().ok().map(|question| Pick { question, answer: None }),
    };
    parsed.ok_or_else(|| {
        format!(
            "`{text}` is not a question's number and an answer's, such as `44:1` for #44's \
             first, or a question's number alone, such as `44` to answer it in your own words"
        )
    })
}

/// Turns a command line into a request, reading nothing: the caller's identity is what its
/// environment names, and its wake socket is found when the request is sent.
/// A post's body as given, or where to read it from: a file or stdin, read once sent.
fn post_body(
    file: Option<&str>,
    text: &[String],
    answer: Option<Pick>,
    here: Option<&Path>,
) -> Result<(String, Option<TextSource>), Failure> {
    if let Some(file) = file {
        Ok((String::new(), Some(TextSource::File(crate::args::file_to_read(file, here)?))))
    } else if text == ["-"] {
        Ok((String::new(), Some(TextSource::Stdin)))
    } else if text.is_empty() && answer.is_none_or(|pick| pick.answer.is_none()) {
        Err(Failure::Refused(format!(
            "`{}` needs a message: as text, as `-` to read stdin, or with --file.",
            spelling::command(POST, "")
        )))
    } else {
        Ok((text.join(" "), None))
    }
}

/// Who is asking, as the daemon is told before it chooses the caller's wake socket.
fn caller(
    identity: &Identity,
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
) -> msg_request::Caller {
    msg_request::Caller {
        as_name: identity.as_name.clone(),
        wake_socket: None,
        offered: Vec::new(),
        pane: environment.get(environment::PANE_NAME).filter(|pane| !pane.is_empty()).cloned(),
        directory: here.map(|here| here.display().to_string()),
        // Distinguish unset from present-but-empty: an empty ZENO_PANE_TOKEN is sent so older
        // daemons and the daemon itself refuse it rather than downgrading to ZENO_PANE.
        token: environment.get(environment::PANE_TOKEN).cloned(),
        harness: identity.harness.clone(),
    }
}

pub fn parse(
    verb: &Verb,
    identity: &Identity,
    environment: &BTreeMap<String, String>,
    here: Option<&Path>,
) -> Result<Messaging, Failure> {
    let caller = caller(identity, environment, here);
    let mut body_from = None;
    let mut policy_from = None;
    let if_unread = matches!(verb, Verb::Read { if_unread: true, .. });
    let mut follow = false;
    let mut answer = None;
    let asked = match verb {
        Verb::Join { name, group } => {
            Asked::Join(msg_request::Join { name: name.clone(), group: group.clone() })
        }
        Verb::Leave { group } => Asked::Leave(msg_request::Leave { group: group.clone() }),
        Verb::Who { group } => Asked::Who(msg_request::Who { group: group.clone() }),
        Verb::Post {
            group,
            to,
            file,
            now,
            when_idle,
            no_reply,
            options,
            recommend,
            answer: pick,
            text,
        } => {
            answer = *pick;
            let (body, source) = post_body(file.as_deref(), text, answer, here)?;
            body_from = source;
            Asked::Post(msg_request::Post {
                group: group.clone(),
                to: to.clone(),
                body,
                delivery: requested_delivery(*now, *when_idle).into(),
                no_reply: *no_reply,
                options: options.clone(),
                recommended: recommended_option(options, *recommend)?,
                ..Default::default()
            })
        }
        Verb::Read { group, .. } => {
            Asked::Read(msg_request::Read { group: group.clone(), ..Default::default() })
        }
        Verb::Ack { group, through } => acking(group, *through),
        Verb::Log { group, since, last, before, follow: following } => {
            follow = *following;
            Asked::Log(msg_request::Log {
                group: group.clone(),
                since: *since,
                follow: false,
                newest: *last,
                before: *before,
                exact_group: false,
            })
        }
        Verb::Wait { group, timeout } => Asked::Wait(msg_request::Wait {
            group: group.clone(),
            timeout_ms: timeout.map(|seconds| seconds.saturating_mul(1000)),
        }),
        Verb::Groups => Asked::Groups(msg_request::Groups {}),
        Verb::Group(GroupVerb::New { group, policy }) => {
            if let Some(policy) = policy {
                policy_from = Some(crate::args::file_to_read(policy, here)?);
            }
            Asked::GroupNew(msg_request::GroupNew { group: group.clone(), ..Default::default() })
        }
        Verb::Group(GroupVerb::Set { group, policy }) => {
            policy_from = Some(crate::args::file_to_read(policy, here)?);
            Asked::GroupSet(msg_request::GroupSet { group: group.clone(), ..Default::default() })
        }
        Verb::Group(GroupVerb::Add { group, names }) => {
            Asked::GroupMembers(msg_request::GroupMembers {
                group: group.clone(),
                add: names.clone(),
                remove: Vec::new(),
            })
        }
        Verb::Group(GroupVerb::Remove { group, names }) => {
            Asked::GroupMembers(msg_request::GroupMembers {
                group: group.clone(),
                add: Vec::new(),
                remove: names.clone(),
            })
        }
        Verb::Group(GroupVerb::Delete { group }) => {
            Asked::GroupDelete(msg_request::GroupDelete { group: group.clone() })
        }
        Verb::Pause { group } => Asked::Pause(msg_request::Pause { group: group.clone() }),
        Verb::Resume { group } => Asked::Resume(msg_request::Resume { group: group.clone() }),
        Verb::Open { .. } | Verb::Close { .. } => {
            unreachable!("`msg open` and `msg close` ask the window, and args sends them there")
        }
    };
    let request = proto::MsgRequest { caller: Some(caller), request: Some(asked) };
    Ok(Messaging { request, body_from, policy_from, if_unread, follow, answer })
}

fn requested_delivery(now: bool, when_idle: bool) -> proto::Delivery {
    match (now, when_idle) {
        (true, _) => proto::Delivery::Now,
        (false, true) => proto::Delivery::WhenIdle,
        (false, false) => proto::Delivery::Unspecified,
    }
}

fn acking(group: &str, through: u64) -> Asked {
    Asked::Ack(msg_request::Ack { group: group.to_string(), through, hook: false })
}

/// Sends the request to this machine's daemon and renders its answer.
pub fn run(
    mut messaging: Messaging,
    environment: &BTreeMap<String, String>,
    input: &mut impl Read,
    json: bool,
) -> Result<String, Trouble> {
    if let Some(from) = &messaging.body_from {
        let body = read_body(from, input)?;
        if let Some(Asked::Post(post)) = messaging.request.request.as_mut() {
            post.body = body;
        }
    }
    if let Some(path) = &messaging.policy_from {
        let group = match messaging.request.request.as_ref() {
            Some(Asked::GroupNew(new)) => new.group.as_str(),
            Some(Asked::GroupSet(set)) => set.group.as_str(),
            _ => "",
        };
        let (policy, pauses) = read_policy(path, group)?;
        match messaging.request.request.as_mut() {
            Some(Asked::GroupNew(new)) => {
                new.policy = Some(policy);
                new.paused = pauses;
            }
            Some(Asked::GroupSet(set)) if pauses => {
                return Err(Trouble::Refused(format!(
                    "{path} says `paused = true`, and `group set` leaves whether {} is paused as \
                     it is: pause it with `zeno msg pause {}`, which holds its wakes until \
                     `resume` wakes each member for what it missed.",
                    set.group, set.group
                )));
            }
            Some(Asked::GroupSet(set)) => set.policy = Some(policy),
            _ => {}
        }
    }
    if let Some(caller) = messaging.request.caller.as_mut() {
        caller.offered = spelling::offered_wake_sockets(environment);
    }
    let socket = daemon::socket_or_refusal(environment)?;
    if let Some(pick) = messaging.answer
        && let Some(Asked::Post(post)) = messaging.request.request.as_mut()
    {
        let question =
            question(&socket, messaging.request.caller.as_ref(), post, pick, environment, json)?;
        answering(post, pick, &question)?;
    }
    let answer = ask(&socket, &messaging.request, Some(MayStart { environment, json }))?;
    render(&messaging.request, &answer, messaging.if_unread, json)
}

/// The question `pick` names in `post`'s group, which `--answer` makes `post` reply to.
fn question(
    socket: &Path,
    caller: Option<&msg_request::Caller>,
    post: &msg_request::Post,
    pick: Pick,
    environment: &BTreeMap<String, String>,
    json: bool,
) -> Result<msg_answer::Message, Trouble> {
    let group = post.group.clone().unwrap_or_default();
    let log = msg_request::Log {
        group: group.clone(),
        since: pick.question.saturating_sub(1),
        before: Some(pick.question + 1),
        ..Default::default()
    };
    let request = proto::MsgRequest { caller: caller.cloned(), request: Some(Asked::Log(log)) };
    let answer = ask(socket, &request, Some(MayStart { environment, json }))?;
    let Some((entries, _)) = render_entries(&answer)? else {
        unreachable!("a log answers with entries or is refused")
    };
    let found = entries.groups.into_iter().flat_map(|group| group.entries).find_map(|entry| {
        match entry.what {
            Some(What::Post(message)) if entry.number == pick.question => Some(message),
            _ => None,
        }
    });
    found.filter(|message| !message.options.is_empty()).ok_or_else(|| {
        Trouble::Refused(format!(
            "#{} in {group} is not a question: no message offering answers has that number \
             there, so nothing was posted. `{}` shows it.",
            pick.question,
            spelling::command(LOG, &format!("--group {group}"))
        ))
    })
}

/// Makes `post` the reply picking `pick` from `question`: the pick as a field, and its words at
/// the top of the body, above whatever note was written, for an agent to read with no new
/// parsing (MIP-9, section 6; Fencil: question-offered-answers-and-fill-reply). A pick of no answer
/// makes the message itself the answer, under the
/// same `Answer:`. Addressed to whoever asked, unless --to says otherwise. An answer to Zeno's own
/// question goes to nobody, since Zeno is never an addressee.
fn answering(
    post: &mut msg_request::Post,
    pick: Pick,
    question: &msg_answer::Message,
) -> Result<(), Trouble> {
    let (body, answer) = if let Some(index) = pick.answer {
        let Some(answer) = question.options.get(index - 1) else {
            return Err(Trouble::Refused(format!(
                "#{} offers {} answers, so --answer {}:{index} names none of them, and nothing \
                 was posted.",
                pick.question,
                question.options.len(),
                pick.question,
            )));
        };
        (posting::answer_body(answer, &post.body), answer.clone())
    } else {
        let Some(body) = posting::words_body(&post.body) else {
            return Err(Trouble::Refused(format!(
                "--answer {} answers #{} in the message's own words, and the message is empty, \
                 so nothing was posted. Write the answer, or pick one of the question's with \
                 --answer {}:N.",
                pick.question, pick.question, pick.question
            )));
        };
        (body, String::new())
    };
    post.body = body;
    post.answering = Some(msg_request::Answering { question: pick.question, answer });
    if post.to.is_empty() && !posting::is_zeno(&question.author) {
        post.to = vec![question.author.clone()];
    }
    Ok(())
}

/// Prints a group's log, then each entry as it lands, until the reader goes away. Each batch is
/// flushed as it is written: the reader is a person watching the log, or a pipe acting on each
/// line.
pub fn follow(
    messaging: &Messaging,
    environment: &BTreeMap<String, String>,
    json: bool,
    out: &mut impl std::io::Write,
) -> Result<(), Trouble> {
    let socket = daemon::socket_or_refusal(environment)?;
    let mut request = messaging.request.clone();
    // Only the first ask may start a daemon: after that one has answered, nothing listening is
    // a handover in progress.
    let mut may_start = Some(MayStart { environment, json });
    loop {
        let answer = ask(&socket, &request, may_start.take())?;
        let Some((entries, shown)) = render_entries(&answer)? else { return Ok(()) };
        let Some(Asked::Log(log)) = request.request.as_mut() else {
            unreachable!("only a log is followed")
        };
        if let Some(last) = entries.groups.iter().flat_map(|group| &group.entries).last() {
            log.since = last.number;
        }
        log.follow = true;
        log.newest = None;
        let text = if json {
            let lines: Vec<String> = entries
                .groups
                .iter()
                .flat_map(|group| group.entries.iter().map(|entry| (&group.group, entry)))
                .map(|(group, entry)| {
                    let mut value = entry_json(entry);
                    value["group"] = group.clone().into();
                    value.to_string()
                })
                .collect();
            lines.join("\n")
        } else {
            entries_text(&entries, false, false, &shown)
        };
        // The reader went away - the pane closed, `| head` had enough. Nobody is left to tell.
        if !text.is_empty() && writeln!(out, "{text}").and_then(|()| out.flush()).is_err() {
            return Ok(());
        }
    }
}

/// A log's entries, or why there are none.
/// A followed log's entries, with what the answer calls the human.
fn render_entries(answer: &proto::Answer) -> Result<Option<(msg_answer::Entries, Shown)>, Trouble> {
    let Some(proto::answer::Detail::Msg(msg)) = &answer.detail else {
        return Err(Trouble::Refused(format!(
            "the zeno-daemon answered with nothing to show: {}",
            answer.reason
        )));
    };
    if answer.outcome() == proto::Outcome::Refused {
        return Err(Trouble::Refused(answer.reason.clone()));
    }
    Ok(match &msg.answer {
        Some(Answer::Entries(entries)) => Some((entries.clone(), Shown::of(msg))),
        _ => None,
    })
}

fn read_body(from: &TextSource, input: &mut impl Read) -> Result<String, Trouble> {
    let bytes = match from {
        TextSource::File(path) => std::fs::read(path).map_err(|error| {
            Trouble::Refused(format!("could not read {path} ({error}), so nothing was posted."))
        })?,
        TextSource::Stdin => {
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes).map_err(|error| {
                Trouble::Refused(format!("could not read stdin ({error}), so nothing was posted."))
            })?;
            bytes
        }
    };
    String::from_utf8(bytes).map_err(|error| {
        Trouble::Refused(format!("the message is not UTF-8 text ({error}), so nothing was posted."))
    })
}

/// A policy file as a person writes it: any field left out keeps the default's value, which
/// lets anyone do anything (MIP-4, section 8; Fencil: messaging-group-policy-as-data).
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    #[serde(default = "everyone_and_the_human_by_author")]
    ring: BTreeMap<String, Vec<String>>,
    #[serde(default = "everyone_by_author")]
    allow: BTreeMap<String, Vec<String>>,
    #[serde(default = "everyone")]
    membership: Vec<String>,
    /// Left out, the daemon's default: anyone.
    may_override: Option<Vec<String>>,
    #[serde(default)]
    delivery: Delivery,
    #[serde(default)]
    paused: bool,
}

/// When a post reaches its recipients unless it says otherwise.
#[derive(Debug, Default, PartialEq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Delivery {
    #[default]
    Now,
    WhenIdle,
}

fn everyone() -> Vec<String> {
    vec!["*".to_string()]
}

fn everyone_by_author() -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([("*".to_string(), everyone())])
}

/// A ring set's `*` leaves out the human, who is rung only by name, so the default names it.
fn everyone_and_the_human_by_author() -> BTreeMap<String, Vec<String>> {
    BTreeMap::from([("*".to_string(), vec!["*".to_string(), "@human".to_string()])])
}

/// What a policy file writes for the group's own name, so one file can name a role per group:
/// `director-{group}` is `director-review` in `review`, and two groups made from it at once do
/// not want the same participant, since a name is unique on its machine.
const GROUP_IN_A_NAME: &str = "{group}";

/// The policy a file holds for `group`, and whether it says to be paused.
fn read_policy(path: &str, group: &str) -> Result<(msg_request::Policy, bool), Trouble> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        Trouble::Refused(format!("could not read the policy file {path} ({error})."))
    })?;
    let file: PolicyFile = toml::from_str(&text).map_err(|error| {
        Trouble::Refused(format!(
            "{path} is not a policy: {error}\nA policy has `ring` and `allow` (tables of author \
             to names), `membership` and `may_override` (names), `delivery` (\"now\" or \"when-idle\") and \
             `paused`; `zeno docs msg` has an example."
        ))
    })?;
    let for_group = |name: String| name.replace(GROUP_IN_A_NAME, group);
    let each = |names: Vec<String>| names.into_iter().map(for_group).collect::<Vec<_>>();
    let names = |map: BTreeMap<String, Vec<String>>| {
        map.into_iter()
            .map(|(author, names)| (for_group(author), msg_request::Names { names: each(names) }))
            .collect()
    };
    let policy = msg_request::Policy {
        ring: names(file.ring),
        allow: names(file.allow),
        membership: each(file.membership),
        may_override: file.may_override.map(|names| msg_request::Names { names: each(names) }),
        delivery: Some(
            match file.delivery {
                Delivery::Now => proto::Delivery::Now,
                Delivery::WhenIdle => proto::Delivery::WhenIdle,
            }
            .into(),
        ),
    };
    Ok((policy, file.paused))
}

/// How long to keep asking a daemon that is handing over to a new one, which is refusing
/// changes until the new one serves, or one still starting, which cannot tell yet who asks. Each
/// takes well under a second.
const HANDOVER_PATIENCE: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_millis(200);

/// How long a request other than a wait may take to be answered.
const PATIENCE: Duration = Duration::from_mins(1);

/// Asks, and asks again while the daemon is handing over to a new one: it refuses changes
/// until the new one serves, and ends the connections of waits in progress. A daemon still
/// starting is asked again too, having done nothing. With `may_start`, a first ask that finds
/// nothing listening starts this machine's daemon and asks that.
fn ask(
    socket: &Path,
    request: &proto::MsgRequest,
    may_start: Option<MayStart>,
) -> Result<proto::Answer, Trouble> {
    let waits = blocks(request);
    let mut patience = Patience::for_request(waits);
    let mut answered_before = false;
    loop {
        let began = Instant::now();
        let answer = ask_once(socket, request, may_start.filter(|_| !answered_before));
        let again = match &answer {
            Ok(answer) => {
                matches!(refusal_of(answer), "handing_over" | "ended" | spelling::STARTING)
            }
            // A wait whose daemon went away mid-wait, and the moment after, when nothing
            // listens yet: what a handoff looks like from here. A daemon never reached at all
            // is not worth waiting for.
            Err(Trouble::Unanswered(_)) => waits,
            Err(Trouble::Unreachable(_)) => waits && answered_before,
            Err(_) => false,
        };
        answered_before |= matches!(answer, Ok(_) | Err(Trouble::Unanswered(_)));
        if !again || !patience.allows_another(began, Instant::now()) {
            return answer;
        }
        std::thread::sleep(RETRY);
    }
}

/// How long asking again may go on while a daemon hands over or starts.
#[derive(Debug)]
struct Patience {
    since: Option<Instant>,
    /// Whether the request waits for something to happen, so that an attempt may rightly run
    /// for a long time before a handover ends it.
    blocks: bool,
}

impl Patience {
    fn for_request(blocks: bool) -> Patience {
        Patience { since: None, blocks }
    }

    /// Whether to ask again after an attempt that began at `began` and ended, at `now`, in a
    /// handover.
    ///
    /// Patience runs from the first handover seen, not from the first request. For a request
    /// that blocks, an attempt that itself lasted that long was a wait that ran until a handover
    /// ended it, and the handover starts now. Any other request's attempt was only slow, and
    /// starting again after each would ask a daemon that answers slowly for ever.
    fn allows_another(&mut self, began: Instant, now: Instant) -> bool {
        if self.blocks && now.duration_since(began) >= HANDOVER_PATIENCE {
            self.since = None;
        }
        let since = *self.since.get_or_insert(now);
        now.duration_since(since) < HANDOVER_PATIENCE
    }
}

/// Whether the request is answered only once something happens, so may take any time.
fn blocks(request: &proto::MsgRequest) -> bool {
    match &request.request {
        Some(Asked::Wait(_)) => true,
        Some(Asked::Log(log)) => log.follow,
        _ => false,
    }
}

fn ask_once(
    socket: &Path,
    request: &proto::MsgRequest,
    may_start: Option<MayStart>,
) -> Result<proto::Answer, Trouble> {
    let (mut stream, welcome) = match may_start {
        Some(may) => daemon::connect_or_start(socket, ConnectionKind::Control, may)?,
        None => daemon::connect_welcomed(socket, ConnectionKind::Control)?,
    };
    let speaks = welcome.protocol.unwrap_or_default();
    if let Some((cannot, minor)) = proto::version::msg_needs(request)
        && let Some(refused) =
            proto::version::too_old(daemon::OURS, Some(&speaks), minor, cannot, "done")
    {
        return Err(Trouble::Refused(refused));
    }
    let patience = (!blocks(request)).then_some(PATIENCE);
    let request = proto::Request { id: 1, service: Some(Service::Msg(request.clone())) };
    daemon::send(&mut stream, socket, &request)?;
    daemon::answer_within(&mut stream, socket, patience).map_err(|trouble| match trouble {
        Trouble::Unanswered(why) => Trouble::Unanswered(format!(
            "{} If this was a post, `zeno msg log` says whether it landed.",
            ended(&why)
        )),
        other => other,
    })
}

fn refusal_of(answer: &proto::Answer) -> &str {
    match &answer.detail {
        Some(proto::answer::Detail::Msg(msg)) => &msg.refusal,
        _ => "",
    }
}

// ---------------------------------------------------------------------------------------------
// What the answer says

fn render(
    request: &proto::MsgRequest,
    answer: &proto::Answer,
    if_unread: bool,
    json: bool,
) -> Result<String, Trouble> {
    let Some(proto::answer::Detail::Msg(msg)) = &answer.detail else {
        return Err(Trouble::Refused(if answer.outcome() == proto::Outcome::Refused {
            format!(
                "this machine's zeno-daemon predates messaging, so it cannot take `{}` \
                 requests ({}). Update Zeno; a new daemon takes over from an old one when the \
                 app starts.",
                spelling::NAMESPACE,
                answer.reason
            )
        } else {
            format!("the zeno-daemon answered with nothing to show: {}", answer.reason)
        }));
    };
    if answer.outcome() == proto::Outcome::Refused {
        return Err(if msg.refusal == "timed_out" {
            Trouble::TimedOut(answer.reason.clone())
        } else if msg.refusal == "unanswered" {
            Trouble::Unanswered(answer.reason.clone())
        } else if msg.refusal == spelling::STARTING {
            Trouble::Unreachable(answer.reason.clone())
        } else {
            Trouble::Refused(answer.reason.clone())
        });
    }
    let Some(said) = &msg.answer else { return Ok(String::new()) };
    let shown = Shown::of(msg);
    Ok(match said {
        Answer::Joined(joined) => joined_text(joined, json, &shown),
        Answer::Left(left) => left_text(left, json),
        Answer::Posted(posted) => {
            return posted_text(posted, json, &shown);
        }
        Answer::Entries(entries) => {
            let is_read = matches!(request.request, Some(Asked::Read(_)));
            if if_unread && !reading::holds_a_message(entries) && !json {
                return Ok(String::new());
            }
            entries_text(entries, is_read && !if_unread, json, &shown)
        }
        Answer::Members(members) => members_text(members, json, &shown),
        Answer::Changed(changed) => changed_text(request, changed, json),
        Answer::Resumed(resumed) => {
            // Resuming is heard or not by the members, not by whoever resumed it.
            let text = match posted_text(resumed, json, &shown) {
                Ok(text) | Err(Trouble::Unheard(text)) => text,
                Err(other) => return Err(other),
            };
            if json {
                text
            } else {
                text.replacen(
                    &format!("posted #{} to {}", resumed.seq, resumed.group),
                    &format!("resumed {}", resumed.group),
                    1,
                )
            }
        }
        Answer::Groups(groups) => groups_text(groups, json),
        Answer::Deleted(deleted) => deleted_text(deleted, json),
        Answer::Acked(acked) => acked_text(acked, json),
        Answer::Notices(notices) => {
            if json {
                let notices: Vec<_> = notices.notices.iter().map(notice_json).collect();
                serde_json::json!({ "notices": notices }).to_string()
            } else {
                let lines: Vec<String> = notices.notices.iter().map(spelling::wake_text).collect();
                lines.join("\n")
            }
        }
    })
}

fn acked_text(acked: &msg_answer::Acked, json: bool) -> String {
    if json {
        return serde_json::json!({
            "group": acked.group,
            "place": acked.place,
            "moved": acked.moved,
        })
        .to_string();
    }
    let (group, place) = (&acked.group, acked.place);
    if acked.moved {
        format!("acknowledged {group} through #{place}")
    } else {
        format!("{group} was read through #{place} already, so nothing moved")
    }
}

fn changed_text(request: &proto::MsgRequest, changed: &msg_answer::Changed, json: bool) -> String {
    if json {
        return serde_json::json!({
            "group": changed.group,
            "seq": changed.seq,
            "added": changed.added,
            "removed": changed.removed,
        })
        .to_string();
    }
    let group = &changed.group;
    match (&request.request, changed.seq) {
        (Some(Asked::GroupNew(_)), _) => format!("made {group} and joined it"),
        (Some(Asked::GroupSet(_)), _) => format!("set {group}'s policy"),
        (Some(Asked::Pause(_)), Some(_)) => format!("paused {group}"),
        (Some(Asked::Pause(_)), None) => format!("{group} was already paused"),
        (Some(Asked::GroupMembers(_)), None) => format!("{group}'s members are unchanged"),
        _ => {
            let mut lines = Vec::new();
            if !changed.added.is_empty() {
                lines.push(format!("added {} to {group}", changed.added.join(", ")));
            }
            if !changed.removed.is_empty() {
                lines.push(format!("removed {} from {group}", changed.removed.join(", ")));
            }
            lines.join("\n")
        }
    }
}

fn deleted_text(deleted: &msg_answer::Deleted, json: bool) -> String {
    if json {
        return serde_json::json!({
            "deleted": deleted.group,
            "entries": deleted.entries,
            "let_go": deleted.let_go,
        })
        .to_string();
    }
    let entries = match deleted.entries {
        1 => "1 entry".to_string(),
        n => format!("{n} entries"),
    };
    if deleted.let_go.is_empty() {
        return format!("deleted {} ({entries})", deleted.group);
    }
    format!("deleted {} ({entries}); let go: {}", deleted.group, deleted.let_go.join(", "))
}

fn groups_text(groups: &msg_answer::Groups, json: bool) -> String {
    let policy_json = |policy: Option<&msg_request::Policy>| {
        let policy = policy.cloned().unwrap_or_default();
        let map = |map: &std::collections::HashMap<String, msg_request::Names>| {
            map.iter()
                .map(|(author, names)| (author.clone(), serde_json::json!(names.names)))
                .collect::<serde_json::Map<_, _>>()
        };
        serde_json::json!({
            "ring": map(&policy.ring),
            "allow": map(&policy.allow),
            "membership": policy.membership,
            "delivery": delivery_word(policy.delivery()),
            "may_override": policy.may_override.map(|names| names.names),
        })
    };
    if json {
        let groups: Vec<_> = groups
            .groups
            .iter()
            .map(|group| {
                serde_json::json!({
                    "group": group.group,
                    "paused": group.paused,
                    "members": group.members,
                    "policy": policy_json(group.policy.as_ref()),
                })
            })
            .collect();
        return serde_json::json!({ "groups": groups }).to_string();
    }
    if groups.groups.is_empty() {
        return "no groups".to_string();
    }
    let width = groups.groups.iter().map(|group| group.group.len()).max().unwrap_or(0);
    groups
        .groups
        .iter()
        .map(|group| {
            let line = format!("{:<width$}  {}", group.group, group.members.join(", "));
            if group.paused { format!("{line}  (paused)") } else { line }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn joined_text(joined: &msg_answer::Joined, json: bool, shown: &Shown) -> String {
    if json {
        let mut value = serde_json::json!({
            "name": joined.name,
            "group": joined.group,
            "created": joined.created,
            "took_over": joined.took_over,
            "groups": joined.groups,
        });
        add_shown(shown, &mut value);
        return value.to_string();
    }
    let name = shown.name(&joined.name);
    let mut text = match &joined.group {
        Some(group) if joined.created => format!("created {group} and joined it as {name}"),
        Some(group) => format!("joined {group} as {name}"),
        None => format!("taking part as {name}"),
    };
    let others: Vec<&str> = joined
        .groups
        .iter()
        .filter(|group| Some(*group) != joined.group.as_ref())
        .map(String::as_str)
        .collect();
    match (joined.took_over, others.is_empty()) {
        (true, true) => text.push_str(" (taken over from a session that had gone)"),
        // A name like `director` outlives the council it directed, and the session taking it
        // over would be woken by every group the gone one was in.
        (true, false) => {
            let leave = spelling::command(LEAVE, "--group <group>");
            let others = others.join(", ");
            let _ = write!(
                text,
                ", taken over from a session that had gone, with its place in {others}; `{leave}` \
                 leaves one you are done with"
            );
        }
        (false, false) => {
            let _ = write!(text, "; also in {}", others.join(", "));
        }
        (false, true) => {}
    }
    text
}

fn left_text(left: &msg_answer::Left, json: bool) -> String {
    if json {
        return serde_json::json!({ "groups": left.groups, "stopped": left.stopped }).to_string();
    }
    match (left.stopped, left.groups.is_empty()) {
        (true, true) => "stopped taking part".to_string(),
        (true, false) => format!("left {} and stopped taking part", left.groups.join(", ")),
        (false, _) => format!("left {}", left.groups.join(", ")),
    }
}

/// A participant a post was for, in the core's terms, which decide whether anybody heard it.
fn reached(reached: &msg_answer::Reached) -> posting::Reached {
    use msg_answer::Reach;
    let reach = match reached.reach() {
        Reach::Woken => posting::Reach::Woken,
        Reach::NextToolCall => posting::Reach::NextToolCall,
        Reach::AlreadyWoken => posting::Reach::AlreadyWoken,
        // A reach this CLI is too old to know is one it cannot claim anybody heard.
        Reach::Waiting | Reach::Unspecified => posting::Reach::Waiting,
        Reach::Gone => posting::Reach::Gone,
        Reach::Deferred => posting::Reach::Deferred,
        Reach::NoAgent => posting::Reach::NoAgent,
        Reach::NoDoorbell => posting::Reach::NoDoorbell,
        Reach::Paused => posting::Reach::Paused,
        Reach::Unreachable => posting::Reach::Unreachable,
    };
    posting::Reached { name: reached.name.clone(), reach }
}

/// What a post did for each participant it was for. Nobody live heard it - nobody woken, to be
/// rung, already woken, held for a resume or a link, or the human - is [`Trouble::Unheard`],
/// printed the same way.
fn posted_text(posted: &msg_answer::Posted, json: bool, shown: &Shown) -> Result<String, Trouble> {
    use msg_answer::Reach;
    let named = |wanted: Reach| -> Vec<&msg_answer::Reached> {
        posted.reached.iter().filter(|reached| reached.reach() == wanted).collect()
    };
    let (woke, next_tool_call, deferred) =
        (named(Reach::Woken), named(Reach::NextToolCall), named(Reach::Deferred));
    let (already, waiting, gone) =
        (named(Reach::AlreadyWoken), named(Reach::Waiting), named(Reach::Gone));
    let (no_agent, no_doorbell) = (named(Reach::NoAgent), named(Reach::NoDoorbell));
    let paused = named(Reach::Paused);
    let unreachable = named(Reach::Unreachable);
    let heard = posting::heard(&posted.reached.iter().map(reached).collect::<Vec<_>>());
    let text = if json {
        let listed = |reached: &[&msg_answer::Reached]| -> Vec<String> {
            reached.iter().map(|reached| reached.name.clone()).collect()
        };
        let everyone: Vec<&msg_answer::Reached> = posted.reached.iter().collect();
        let doing = by_name(&everyone, |reached| activity(reached.activity()).map(Into::into));
        let until = by_name(&deferred, |reached| Some(until_key(reached.until()).into()));
        let held = by_name(&deferred, |reached| reached.held.clone().map(Into::into));
        let mut value = serde_json::json!({
            "group": posted.group,
            "seq": posted.seq,
            "woke": listed(&woke),
            "next_tool_call": listed(&next_tool_call),
            "deferred": listed(&deferred),
            "already_woken": listed(&already),
            "waiting": listed(&waiting),
            "gone": listed(&gone),
            "no_agent": listed(&no_agent),
            "no_doorbell": listed(&no_doorbell),
            "paused": listed(&paused),
            "unreachable": listed(&unreachable),
            "doing": doing,
            "until": until,
            "held": held,
        });
        add_shown(shown, &mut value);
        value.to_string()
    } else {
        // A pane's id goes in with what else is said of it: `otter (p1, idle)`.
        let with = |reached: &msg_answer::Reached, also: Option<&str>| {
            let (name, id) = match shown.called.get(&reached.name) {
                Some(called) => (called.clone(), Some(reached.name.as_str())),
                None => (shown.name(&reached.name), None),
            };
            let said: Vec<&str> =
                id.into_iter().chain(activity(reached.activity())).chain(also).collect();
            if said.is_empty() { name } else { format!("{name} ({})", said.join(", ")) }
        };
        let mut lines = vec![format!("posted #{} to {}", posted.seq, posted.group)];
        let mut woken: Vec<String> = woke.iter().map(|reached| with(reached, None)).collect();
        woken.extend(already.iter().map(|reached| with(reached, Some("already woken"))));
        if !woken.is_empty() {
            lines.push(format!("woke: {}", woken.join(", ")));
        }
        if !next_tool_call.is_empty() {
            let hooked: Vec<String> =
                next_tool_call.iter().map(|reached| with(reached, None)).collect();
            lines.push(format!("at its next tool call: {}", hooked.join(", ")));
        }
        for until in [Until::Idle, Until::Unblocked, Until::Prompt, Until::Agent, Until::Reading] {
            let later: Vec<String> = deferred
                .iter()
                .filter(|reached| reached.until() == until)
                .map(|reached| with(reached, reached.held.as_deref()))
                .collect();
            if !later.is_empty() {
                lines.push(format!("rung once {}: {}", until_text(until), later.join(", ")));
            }
        }
        if !paused.is_empty() {
            let held: Vec<String> = paused.iter().map(|reached| with(reached, None)).collect();
            lines.push(format!("held while {} is paused: {}", posted.group, held.join(", ")));
        }
        let mut not: Vec<String> = gone.iter().map(|reached| with(reached, Some("gone"))).collect();
        not.extend(no_agent.iter().map(|reached| with(reached, Some("no agent in its pane"))));
        not.extend(
            no_doorbell.iter().map(|reached| with(reached, Some("its prompt cannot be read"))),
        );
        not.extend(
            waiting
                .iter()
                .map(|reached| with(reached, Some(unless_human(reached, "sees it when it reads")))),
        );
        not.extend(unreachable.iter().map(|reached| {
            let why = "its machine cannot be reached; it sees this once it can";
            with(reached, Some(unless_human(reached, why)))
        }));
        if !not.is_empty() {
            lines.push(format!("not woken: {}", not.join(", ")));
        }
        lines.join("\n")
    };
    if heard { Ok(text) } else { Err(Trouble::Unheard(text)) }
}

/// What `said` says of each of `reached`, by name, leaving out those it says nothing of.
fn by_name(
    reached: &[&msg_answer::Reached],
    said: impl Fn(&msg_answer::Reached) -> Option<serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    reached.iter().filter_map(|reached| Some((reached.name.clone(), said(reached)?))).collect()
}

/// Why `reached` was not woken: `why`, unless it is the human, who is notified when a window
/// opens - which is also what links the machines when the human is on one that cannot be reached.
fn unless_human(reached: &msg_answer::Reached, why: &'static str) -> &'static str {
    if is_human(&reached.name) { "notified when a window opens" } else { why }
}

/// What a deferred ring waits for, as the post's answer says it. A daemon from before the
/// reason was sent deferred only until its agent was idle.
fn until_text(until: Until) -> &'static str {
    match until {
        Until::Idle | Until::Unspecified => "idle",
        Until::Unblocked => "it is not blocked",
        Until::Prompt => "its prompt is empty",
        Until::Agent => "an agent is found",
        Until::Reading => "it reads its input",
    }
}

fn until_key(until: Until) -> &'static str {
    match until {
        Until::Idle | Until::Unspecified => "idle",
        Until::Unblocked => "unblocked",
        Until::Prompt => "prompt",
        Until::Agent => "agent",
        Until::Reading => "reading",
    }
}

/// What an agent in a pane is doing, as its daemon's detection reads it.
fn activity(activity: msg_answer::Activity) -> Option<&'static str> {
    match activity {
        msg_answer::Activity::Unspecified => None,
        msg_answer::Activity::Working => Some("working"),
        msg_answer::Activity::Blocked => Some("blocked"),
        msg_answer::Activity::Idle => Some("idle"),
        msg_answer::Activity::Waiting => Some("waiting"),
        msg_answer::Activity::Stuck => Some("stuck"),
    }
}

/// [`reading::entries_text`], or with `json` the same entries as JSON.
fn entries_text(
    entries: &msg_answer::Entries,
    say_when_empty: bool,
    json: bool,
    shown: &Shown,
) -> String {
    if !json {
        return reading::entries_text(entries, say_when_empty, shown);
    }
    let groups: Vec<_> = entries
        .groups
        .iter()
        .map(|group| {
            let entries: Vec<_> = group.entries.iter().map(entry_json).collect();
            serde_json::json!({
                "group": group.group,
                "entries": entries,
                "behind": group.behind,
                "earlier": group.earlier,
            })
        })
        .collect();
    let mut value = serde_json::json!({ "groups": groups });
    add_shown(shown, &mut value);
    value.to_string()
}

/// What `--json` adds beside the names it leaves as they are.
fn add_shown(shown: &Shown, value: &mut serde_json::Value) {
    if !shown.human.is_empty() {
        value["human_name"] = shown.human.clone().into();
    }
    if !shown.called.is_empty() {
        value["called"] = serde_json::json!(shown.called);
    }
}

/// The `--option` that `--recommend N` names, counting from 1.
fn recommended_option(
    options: &[String],
    recommend: Option<usize>,
) -> Result<Option<String>, Failure> {
    let Some(n) = recommend else { return Ok(None) };
    match n.checked_sub(1).and_then(|at| options.get(at)) {
        Some(option) => Ok(Some(option.clone())),
        None => Err(Failure::Refused(format!(
            "--recommend {n} names no --option: the post offers {}, numbered from 1.",
            options.len()
        ))),
    }
}

fn delivery_word(mode: proto::Delivery) -> Option<&'static str> {
    match mode {
        proto::Delivery::Now => Some("now"),
        proto::Delivery::WhenIdle => Some("when_idle"),
        proto::Delivery::Unspecified => None,
    }
}

fn entry_json(entry: &msg_answer::Entry) -> serde_json::Value {
    let mut value = serde_json::json!({ "seq": entry.number, "at_ms": entry.at_ms });
    match &entry.what {
        Some(What::Post(message)) => {
            value["author"] = message.author.clone().into();
            if message.author_kind() == msg_answer::AuthorKind::Canvas {
                value["author_kind"] = "canvas".into();
            }
            value["to"] = message.to.clone().into();
            value["body"] = message.body.clone().into();
            if let Some(delivery) = delivery_word(message.delivery()) {
                value["delivery"] = delivery.into();
            }
            if let Some(over) = message.r#override {
                value["override"] = over.into();
            }
            if !message.options.is_empty() {
                value["options"] = message.options.clone().into();
            }
            if let Some(recommended) = &message.recommended {
                value["recommended"] = recommended.clone().into();
            }
            if let Some(answering) = &message.answering {
                value["answering"] = serde_json::json!({
                    "question": answering.question,
                    "answer": answering.answer,
                });
            }
            if let Some(via) = &message.via {
                value["via"] = via.clone().into();
            }
            if let Some(plugin) = &message.via_plugin {
                value["via_plugin"] = plugin.clone().into();
            }
            if let Some(pane) = &message.via_pane {
                value["via_pane"] = pane.clone().into();
            }
        }
        Some(What::Made(by)) => value["created"] = by.clone().into(),
        Some(What::Joined(who)) => value["joined"] = who.clone().into(),
        Some(What::Left(who)) => value["left"] = who.clone().into(),
        Some(What::Changed(changed)) => {
            value["changed"] =
                serde_json::json!({ "by": changed.by, "change": change_text(changed) });
        }
        None => {}
    }
    value
}

fn members_text(members: &msg_answer::Members, json: bool, shown: &Shown) -> String {
    let liveness = |member: &msg_answer::Member| match member.liveness() {
        msg_answer::Liveness::Alive => "alive",
        msg_answer::Liveness::Gone => "gone",
        msg_answer::Liveness::Human => "human",
        msg_answer::Liveness::Unreachable => "unreachable",
        msg_answer::Liveness::Unspecified => "unknown",
    };
    if json {
        let members: Vec<_> = members
            .members
            .iter()
            .map(|member| {
                serde_json::json!({
                    "name": member.name,
                    "liveness": liveness(member),
                    "activity": activity(member.activity()),
                    "pane": member.pane,
                    "groups": member.groups,
                    "unread": member.unread.iter().map(|unread| serde_json::json!({
                        "group": unread.group,
                        "first": unread.first,
                        "first_at_ms": unread.first_at_ms,
                        "from": unread.from,
                        "why": unread.why,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        let mut value = serde_json::json!({ "members": members });
        add_shown(shown, &mut value);
        return value.to_string();
    }
    if members.members.is_empty() {
        return "nobody".to_string();
    }
    let states: Vec<String> = members
        .members
        .iter()
        .map(|member| match activity(member.activity()) {
            Some(doing) => format!("{} ({doing})", liveness(member)),
            None => liveness(member).to_string(),
        })
        .collect();
    let names: Vec<String> =
        members.members.iter().map(|member| shown.name(&member.name)).collect();
    let width = names.iter().map(String::len).max().unwrap_or(0);
    let state_width = states.iter().map(String::len).max().unwrap_or(0);
    members
        .members
        .iter()
        .zip(&states)
        .zip(&names)
        .map(|((member, state), name)| {
            let groups = if member.groups.is_empty() {
                "in no group".to_string()
            } else {
                member.groups.join(", ")
            };
            let mut lines = vec![format!("{name:<width$}  {state:<state_width$}  {groups}")];
            // Under its member, since that is who it waits on; who posted it says who waits.
            lines.extend(member.unread.iter().map(|unread| {
                let from: Vec<String> =
                    unread.from.iter().map(|author| shown.name(author)).collect();
                format!(
                    "  has not read #{} in {}, from {}: {}",
                    unread.first,
                    unread.group,
                    from.join(", "),
                    unread.why
                )
            }));
            lines.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn notice_json(notice: &msg_answer::Notice) -> serde_json::Value {
    serde_json::json!({
        "group": notice.group,
        "first": notice.first,
        "last": notice.last,
        "count": notice.count,
        "to_you": notice.to_you,
        "now_count": notice.now_count,
        "from": notice.from,
        "text": spelling::wake_text(notice),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `zeno msg post <words>` would send, or the kind of refusal clap gave.
    fn posted(words: &[&str]) -> Result<(String, Vec<String>, bool, Option<TextSource>), String> {
        let argv: Vec<String> =
            ["msg", "post", "--to", "otter"].iter().chain(words).map(ToString::to_string).collect();
        match crate::args::parse(&argv, &BTreeMap::new(), None) {
            Ok(crate::args::Invocation { asking: crate::args::Asking::Message(sent), .. }) => {
                match sent.request.request {
                    Some(Asked::Post(post)) => {
                        let now = post.delivery() == proto::Delivery::Now;
                        Ok((post.body, post.options, now, sent.body_from))
                    }
                    other => Err(format!("not a post: {other:?}")),
                }
            }
            Ok(_) => Err("not a message".to_string()),
            Err(Failure::Usage(error)) => Err(format!("{:?}", error.kind())),
            Err(Failure::Refused(refusal)) => Err(refusal),
        }
    }

    /// Flags typed after the message are the flags they look like. They used to be swallowed as
    /// more message text, so a question went out with no answers to tap.
    #[test]
    fn a_post_reads_flags_after_its_text() {
        let (body, answers, now, _) =
            posted(&["Ready?", "--option", "Yes", "--option", "No", "--now"]).unwrap();
        assert_eq!(body, "Ready?");
        assert_eq!(answers, ["Yes", "No"]);
        assert!(now);
    }

    /// A post asks for one delivery against its group's, or for none; `--urgent` is gone, since
    /// a post reaches its recipients at once unless its group says otherwise.
    #[test]
    fn a_post_asks_for_now_or_when_idle_and_never_both() {
        assert!(posted(&["hi", "--now"]).unwrap().2);
        assert!(!posted(&["hi"]).unwrap().2);
        assert_eq!(posted(&["hi", "--now", "--when-idle"]).unwrap_err(), "ArgumentConflict");
        assert_eq!(posted(&["hi", "--urgent"]).unwrap_err(), "UnknownArgument");
    }

    /// `--help` after the message asks for help, and a post that was never meant is not sent.
    #[test]
    fn help_after_a_posts_text_is_help_and_posts_nothing() {
        assert_eq!(posted(&["Ready?", "--help"]).unwrap_err(), "DisplayHelp");
    }

    /// A flag-shaped word that is no flag of `post` is refused rather than posted as text.
    #[test]
    fn an_unknown_flag_after_a_posts_text_is_refused() {
        assert_eq!(posted(&["Ready?", "--bogus"]).unwrap_err(), "UnknownArgument");
    }

    /// Words that really are the message, flags among them, go through `--`, and several
    /// unquoted words still join.
    #[test]
    fn a_post_after_two_dashes_is_all_text() {
        let (body, answers, _, _) = posted(&["--", "pass", "--help", "to", "it"]).unwrap();
        assert_eq!(body, "pass --help to it");
        assert!(answers.is_empty());
        assert_eq!(posted(&["hello", "there"]).unwrap().0, "hello there");
        assert!(matches!(posted(&["-"]).unwrap().3, Some(TextSource::Stdin)));
    }

    /// A join says which groups the name is in besides the one joined, and a name taken over
    /// says so together with how to leave what came with it.
    #[test]
    fn a_join_says_what_else_the_name_is_in() {
        let joined = |took_over, groups: &[&str]| msg_answer::Joined {
            name: "director".to_string(),
            group: Some("review".to_string()),
            created: false,
            took_over,
            groups: groups.iter().map(ToString::to_string).collect(),
        };
        assert_eq!(
            joined_text(&joined(false, &["review"]), false, &Shown::default()),
            "joined review as director"
        );
        assert_eq!(
            joined_text(&joined(false, &["alpha", "review"]), false, &Shown::default()),
            "joined review as director; also in alpha"
        );
        assert_eq!(
            joined_text(&joined(true, &["review"]), false, &Shown::default()),
            "joined review as director (taken over from a session that had gone)"
        );
        let took_over =
            joined_text(&joined(true, &["alpha", "demo", "review"]), false, &Shown::default());
        assert!(
            took_over.starts_with(
                "joined review as director, taken over from a session that had gone, with its \
                 place in alpha, demo; `"
            ),
            "{took_over}"
        );
        assert!(took_over.ends_with("leave --group <group>` leaves one you are done with"));
    }

    #[test]
    fn what_an_older_protocol_does_not_know_is_asked_of_a_newer_daemon_only() {
        let asked = |request| proto::MsgRequest { caller: None, request: Some(request) };
        let wait = asked(Asked::Wait(msg_request::Wait::default()));
        let join = asked(Asked::Join(msg_request::Join::default()));
        let pause = asked(Asked::Pause(msg_request::Pause { group: "g".to_string() }));
        let at_work = asked(Asked::Read(msg_request::Read {
            hook: msg_request::read::Hook::AtWork as i32,
            ..Default::default()
        }));
        assert_eq!(proto::version::msg_needs(&wait), None);
        assert_eq!(proto::version::msg_needs(&join), None);
        assert_eq!(proto::version::msg_needs(&pause).map(|(_, minor)| minor), Some(1));
        assert_eq!(
            proto::version::msg_needs(&at_work).map(|(_, minor)| minor),
            Some(proto::version::HOOK_READS)
        );
    }

    #[test]
    fn choosing_delivery_requires_the_protocol_that_carries_it() {
        let asked = |request| proto::MsgRequest { caller: None, request: Some(request) };
        let post = |delivery: proto::Delivery| {
            asked(Asked::Post(msg_request::Post {
                delivery: delivery.into(),
                ..Default::default()
            }))
        };
        assert_eq!(proto::version::msg_needs(&post(proto::Delivery::Unspecified)), None);
        for mode in [proto::Delivery::Now, proto::Delivery::WhenIdle] {
            assert_eq!(
                proto::version::msg_needs(&post(mode)).map(|(_, minor)| minor),
                Some(proto::version::DELIVERY)
            );
        }
        let policy = msg_request::Policy {
            may_override: Some(msg_request::Names { names: vec![] }),
            ..Default::default()
        };
        let new = asked(Asked::GroupNew(msg_request::GroupNew {
            group: "g".to_string(),
            policy: Some(policy),
            paused: false,
            ..Default::default()
        }));
        assert_eq!(
            proto::version::msg_needs(&new).map(|(_, minor)| minor),
            Some(proto::version::DELIVERY)
        );
    }

    #[test]
    fn implicit_addressed_posts_require_a_daemon_that_keeps_them_direct() {
        let needs = |group| {
            proto::version::msg_needs(&proto::MsgRequest {
                request: Some(Asked::Post(msg_request::Post {
                    group,
                    to: vec!["reviewer".to_string()],
                    ..Default::default()
                })),
                ..Default::default()
            })
        };
        assert_eq!(needs(None).map(|(_, minor)| minor), Some(proto::version::EXACT_POST_MEMBERS));
        assert_eq!(needs(Some("review".to_string())), None);
    }

    /// A daemon before 1.8 would keep a question without its answers and answer a page with the
    /// whole log.
    #[test]
    fn answers_and_a_paged_log_are_asked_of_1_8_or_later_only() {
        let asked = |request| proto::MsgRequest { caller: None, request: Some(request) };
        let question = asked(Asked::Post(msg_request::Post {
            options: vec!["Yes".to_string()],
            ..Default::default()
        }));
        let reply = |answer: &str| {
            asked(Asked::Post(msg_request::Post {
                answering: Some(msg_request::Answering { question: 4, answer: answer.to_string() }),
                ..Default::default()
            }))
        };
        let log = |newest, follow| {
            asked(Asked::Log(msg_request::Log { newest, follow, ..Default::default() }))
        };
        for request in [&question, &reply("Yes"), &log(Some(5), true)] {
            assert_eq!(
                proto::version::msg_needs(request).map(|(_, minor)| minor),
                Some(8),
                "{request:?}"
            );
        }
        assert_eq!(proto::version::msg_needs(&log(None, false)), None);
    }

    /// A daemon before 1.10 would refuse an answer in words as not offering the empty answer.
    #[test]
    fn an_answer_in_words_is_asked_of_1_10_or_later_only() {
        let in_words = proto::MsgRequest {
            caller: None,
            request: Some(Asked::Post(msg_request::Post {
                answering: Some(msg_request::Answering { question: 4, answer: String::new() }),
                ..Default::default()
            })),
        };
        let needs = proto::version::msg_needs(&in_words).map(|(_, minor)| minor);
        assert_eq!(needs, Some(proto::version::ANSWERS_IN_WORDS));
    }

    /// A daemon before 1.10 decodes a recommending question and drops the recommendation
    /// without a word, so the question is asked of 1.10 or later only, where 1.8 would do
    /// without it.
    #[test]
    fn a_recommendation_is_asked_of_1_10_or_later_only() {
        let question = |recommended: Option<&str>| proto::MsgRequest {
            caller: None,
            request: Some(Asked::Post(msg_request::Post {
                options: vec!["Yes".to_string(), "No".to_string()],
                recommended: recommended.map(str::to_string),
                ..Default::default()
            })),
        };
        let needs = proto::version::msg_needs(&question(Some("No"))).map(|(_, minor)| minor);
        assert_eq!(needs, Some(proto::version::RECOMMENDS_ANSWERS));
        let needs = proto::version::msg_needs(&question(None)).map(|(_, minor)| minor);
        assert_eq!(needs, Some(proto::version::ANSWERS));
    }

    #[test]
    fn a_ring_at_a_dialog_says_what_it_waits_for() {
        let posted = msg_answer::Posted {
            group: "review".to_string(),
            seq: 9,
            reached: vec![msg_answer::Reached {
                name: "critic".to_string(),
                reach: msg_answer::Reach::Deferred.into(),
                activity: msg_answer::Activity::Blocked.into(),
                until: Until::Unblocked.into(),
                held: None,
                outcome_known: true,
            }],
            already: false,
        };
        assert_eq!(
            posted_text(&posted, false, &Shown::default()).unwrap(),
            "posted #9 to review\nrung once it is not blocked: critic (blocked)"
        );
        let json: serde_json::Value =
            serde_json::from_str(&posted_text(&posted, true, &Shown::default()).unwrap()).unwrap();
        assert_eq!(json["until"]["critic"], "unblocked");
    }

    /// A post to an agent whose program stopped reading says so, and that it is rung once the
    /// program reads, rather than `woke: worker (idle)` about an agent that will never see it.
    #[test]
    fn a_post_to_a_stuck_agent_says_it_waits_for_the_agent_to_read() {
        let posted = msg_answer::Posted {
            group: "review".to_string(),
            seq: 4,
            reached: vec![msg_answer::Reached {
                name: "worker".to_string(),
                reach: msg_answer::Reach::Deferred.into(),
                activity: msg_answer::Activity::Stuck.into(),
                until: Until::Reading.into(),
                held: None,
                outcome_known: true,
            }],
            already: false,
        };
        assert_eq!(
            posted_text(&posted, false, &Shown::default()).unwrap(),
            "posted #4 to review\nrung once it reads its input: worker (stuck)"
        );
        let json: serde_json::Value =
            serde_json::from_str(&posted_text(&posted, true, &Shown::default()).unwrap()).unwrap();
        assert_eq!(json["doing"]["worker"], "stuck");
        assert_eq!(json["until"]["worker"], "reading");
    }

    /// A ring the doorbell held as the post was made says what held it, in the words the
    /// doorbell recorded, so its author need not wait for the stall notice to learn it.
    #[test]
    fn a_post_held_at_its_agents_prompt_says_what_held_it() {
        let box_over = "Claude Code's box for a bug report it drafted covers its prompt";
        let posted = msg_answer::Posted {
            group: "review".to_string(),
            seq: 5,
            reached: vec![msg_answer::Reached {
                name: "lead".to_string(),
                reach: msg_answer::Reach::Deferred.into(),
                activity: msg_answer::Activity::Idle.into(),
                until: Until::Prompt.into(),
                held: Some(box_over.to_string()),
                outcome_known: true,
            }],
            already: false,
        };
        assert_eq!(
            posted_text(&posted, false, &Shown::default()).unwrap(),
            format!("posted #5 to review\nrung once its prompt is empty: lead (idle, {box_over})")
        );
        let json: serde_json::Value =
            serde_json::from_str(&posted_text(&posted, true, &Shown::default()).unwrap()).unwrap();
        assert_eq!(json["held"]["lead"], box_over);
    }

    /// A post a program made for its author shows the program beside the author, as MIP-10
    /// decided (question D; Fencil: public-api-client-via-attribution), and `--json` says it.
    #[test]
    fn a_programs_post_shows_the_program_beside_its_author() {
        let message = msg_answer::Message {
            author: "@human".to_string(),
            to: vec!["builder".to_string()],
            body: "ship it".to_string(),
            via: Some("lookout".to_string()),
            ..Default::default()
        };
        let entry =
            msg_answer::Entry { number: 3, what: Some(What::Post(message)), ..Default::default() };
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "review".to_string(),
                entries: vec![entry.clone()],
                behind: None,
                earlier: false,
            }],
        };
        let shown = Shown { human: "Alex".to_string(), ..Shown::default() };
        assert_eq!(
            entries_text(&entries, true, false, &shown),
            "--- review #3 | Alex (@human) via lookout -> builder ---\nship it\n\
             --- end review #3 | Alex (@human) via lookout ---"
        );
        assert_eq!(entry_json(&entry)["via"], "lookout");
    }

    /// Zeno's post for a plugin names the plugin beside Zeno, and `--json` says it.
    #[test]
    fn a_plugins_post_shows_the_plugin_beside_zeno() {
        let message = msg_answer::Message {
            author: "@zeno".to_string(),
            to: vec!["builder".to_string()],
            body: "Your context is 80% full.".to_string(),
            via_plugin: Some("compaction".to_string()),
            ..Default::default()
        };
        let entry =
            msg_answer::Entry { number: 3, what: Some(What::Post(message)), ..Default::default() };
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "builder".to_string(),
                entries: vec![entry.clone()],
                behind: None,
                earlier: false,
            }],
        };
        let text = entries_text(&entries, true, false, &Shown::default());
        assert!(text.starts_with("--- builder #3 | @zeno via compaction -> builder ---"), "{text}");
        assert_eq!(entry_json(&entry)["via_plugin"], "compaction");
    }

    /// A post an agent's pane made as the human names that pane beside the person, by its
    /// callsign, so a reader can tell it from the person's own; `--json` gives the participant.
    #[test]
    fn a_post_made_as_the_human_from_a_pane_shows_the_pane() {
        let message = msg_answer::Message {
            author: "@human".to_string(),
            to: vec!["lead".to_string()],
            body: "Answer: Yes".to_string(),
            via_pane: Some("p29te12q4t".to_string()),
            ..Default::default()
        };
        let entry =
            msg_answer::Entry { number: 4, what: Some(What::Post(message)), ..Default::default() };
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "review".to_string(),
                entries: vec![entry.clone()],
                behind: None,
                earlier: false,
            }],
        };
        let shown = Shown {
            human: "Alex".to_string(),
            called: [("p29te12q4t".to_string(), "otter".to_string())].into(),
        };
        let text = entries_text(&entries, true, false, &shown);
        assert!(
            text.starts_with("--- review #4 | Alex (@human) via otter (p29te12q4t) -> lead ---"),
            "{text}"
        );
        assert_eq!(entry_json(&entry)["via_pane"], "p29te12q4t");
    }

    /// The human is shown by the name the app set, beside the address an agent writes in `--to`,
    /// wherever `read` or `log` prints it; nobody else changes.
    #[test]
    fn the_human_is_shown_by_name_beside_its_address() {
        let message = msg_answer::Message {
            author: "@human".to_string(),
            to: vec!["builder".to_string(), "@human@lap".to_string()],
            body: "go".to_string(),
            delivery: Some(proto::Delivery::WhenIdle.into()),
            ..Default::default()
        };
        let entry =
            |seq, what| msg_answer::Entry { number: seq, what: Some(what), ..Default::default() };
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "review".to_string(),
                entries: vec![
                    entry(2, What::Joined("@human".to_string())),
                    entry(3, What::Post(message)),
                ],
                behind: None,
                earlier: false,
            }],
        };
        assert_eq!(
            entries_text(
                &entries,
                true,
                false,
                &Shown { human: "Alex".to_string(), ..Shown::default() }
            ),
            "--- review #2 | Alex (@human) joined ---\n\
             --- review #3 | Alex (@human) -> builder, Alex (@human@lap) ---\ngo\n\
             --- end review #3 | Alex (@human) ---"
        );
        assert!(
            entries_text(&entries, true, false, &Shown::default())
                .starts_with("--- review #2 | @human joined")
        );

        let member = |name: &str, liveness| msg_answer::Member {
            name: name.to_string(),
            liveness: liveness as i32,
            groups: vec!["review".to_string()],
            ..msg_answer::Member::default()
        };
        let members = msg_answer::Members {
            members: vec![
                member("@human", msg_answer::Liveness::Human),
                member("builder", msg_answer::Liveness::Gone),
            ],
        };
        assert_eq!(
            members_text(&members, false, &Shown { human: "Alex".to_string(), ..Shown::default() }),
            "Alex (@human)  human  review\nbuilder        gone   review"
        );
    }

    /// `who` says, under each member, what waits on it unread and why, so whoever posted it can
    /// see a held wake without waiting for the stall notice.
    #[test]
    fn who_says_what_waits_on_each_member_and_why() {
        let held = "a wake for it is held because its prompt holds something typed and not sent";
        let members = msg_answer::Members {
            members: vec![msg_answer::Member {
                name: "lexer".to_string(),
                liveness: msg_answer::Liveness::Alive.into(),
                activity: msg_answer::Activity::Idle.into(),
                groups: vec!["review".to_string()],
                unread: vec![msg_answer::Unread {
                    group: "review".to_string(),
                    first: 16,
                    first_at_ms: 1_700_000_000_000,
                    from: vec!["director-review".to_string(), "@human".to_string()],
                    why: held.to_string(),
                }],
                ..msg_answer::Member::default()
            }],
        };
        let shown = Shown { human: "Alex".to_string(), ..Shown::default() };
        assert_eq!(
            members_text(&members, false, &shown),
            format!(
                "lexer  alive (idle)  review\n  has not read #16 in review, from director-review, \
                 Alex (@human): {held}"
            )
        );
        let json: serde_json::Value =
            serde_json::from_str(&members_text(&members, true, &shown)).unwrap();
        let unread = &json["members"][0]["unread"][0];
        assert_eq!(unread["first"], 16);
        assert_eq!(unread["first_at_ms"], 1_700_000_000_000_u64);
        assert_eq!(unread["why"], held);
    }

    /// An agent known by its pane is shown by what the pane is called, beside the pane's id, which
    /// stays what `--to` takes: once the pane closes, another may go by its name.
    #[test]
    fn an_agent_in_a_pane_is_shown_by_its_panes_name_beside_its_id() {
        let message = msg_answer::Message {
            author: "p29te12q4t".to_string(),
            to: vec!["integrator".to_string()],
            body: "done".to_string(),
            delivery: Some(proto::Delivery::WhenIdle.into()),
            ..Default::default()
        };
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "integrator+otter".to_string(),
                entries: vec![msg_answer::Entry {
                    number: 4,
                    what: Some(What::Post(message)),
                    ..Default::default()
                }],
                behind: None,
                earlier: false,
            }],
        };
        let shown = Shown {
            called: BTreeMap::from([("p29te12q4t".to_string(), "otter".to_string())]),
            ..Shown::default()
        };
        assert_eq!(
            entries_text(&entries, true, false, &shown),
            "--- integrator+otter #4 | otter (p29te12q4t) -> integrator ---\ndone\n\
             --- end integrator+otter #4 | otter (p29te12q4t) ---"
        );
        let json: serde_json::Value =
            serde_json::from_str(&entries_text(&entries, true, true, &shown)).unwrap();
        assert_eq!(json["called"]["p29te12q4t"], "otter", "{json}");
        assert_eq!(json["groups"][0]["entries"][0]["author"], "p29te12q4t", "{json}");
    }

    /// Most posts reach their recipients at once, so a mark on each would say nothing: a read
    /// shows none, and a reader knows from its wake whether to read now.
    #[test]
    fn a_message_read_carries_no_mark_of_how_it_was_delivered() {
        let message = msg_answer::Message {
            author: "director".to_string(),
            to: vec!["builder".to_string()],
            body: "stop".to_string(),
            delivery: Some(proto::Delivery::Now.into()),
            ..Default::default()
        };
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "review".to_string(),
                entries: vec![msg_answer::Entry {
                    number: 4,
                    what: Some(What::Post(message)),
                    ..Default::default()
                }],
                behind: None,
                earlier: false,
            }],
        };
        assert_eq!(
            entries_text(&entries, true, false, &Shown::default()),
            "--- review #4 | director -> builder ---\nstop\n--- end review #4 | director ---"
        );
    }

    /// A question prints its answers after the body, numbered as `--answer` counts them, with
    /// the command that picks one; a reply says which question it answers.
    #[test]
    fn a_question_prints_its_answers_and_a_reply_what_it_answers() {
        let question = msg_answer::Message {
            author: "builder".to_string(),
            to: vec!["@human".to_string()],
            body: "run the contract tier?".to_string(),
            options: vec!["Run it now".to_string(), "Skip it".to_string()],
            recommended: Some("Skip it".to_string()),
            ..Default::default()
        };
        let reply = msg_answer::Message {
            author: "@human".to_string(),
            to: vec!["builder".to_string()],
            body: "Answer: Skip it".to_string(),
            answering: Some(msg_request::Answering { question: 4, answer: "Skip it".to_string() }),
            ..Default::default()
        };
        let entry = |number, message| msg_answer::Entry {
            number,
            what: Some(What::Post(message)),
            ..Default::default()
        };
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "review".to_string(),
                entries: vec![entry(4, question), entry(5, reply)],
                ..Default::default()
            }],
        };
        assert_eq!(
            entries_text(&entries, true, false, &Shown::default()),
            "--- review #4 | builder -> @human ---\n\
             run the contract tier?\n\
             \n\
             Answers (reply with `zeno msg post --group review --answer 4:N`):\n\
             1. Run it now\n\
             2. Skip it (recommended)\n\
             --- end review #4 | builder ---\n\
             --- review #5 | @human -> builder, answering #4 ---\n\
             Answer: Skip it\n\
             --- end review #5 | @human ---"
        );
        let json: serde_json::Value =
            serde_json::from_str(&entries_text(&entries, true, true, &Shown::default())).unwrap();
        let logged = &json["groups"][0]["entries"];
        assert_eq!(logged[0]["options"], serde_json::json!(["Run it now", "Skip it"]));
        assert_eq!(logged[0]["recommended"], "Skip it");
        assert_eq!(logged[1]["answering"], serde_json::json!({"question": 4, "answer": "Skip it"}));
    }

    /// A page that left earlier entries out names the command for the page before it.
    #[test]
    fn a_page_of_a_log_says_how_to_ask_for_the_one_before() {
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "review".to_string(),
                entries: vec![msg_answer::Entry {
                    number: 41,
                    what: Some(What::Joined("critic".to_string())),
                    ..Default::default()
                }],
                earlier: true,
                ..Default::default()
            }],
        };
        assert_eq!(
            entries_text(&entries, false, false, &Shown::default()),
            "--- review #41 | critic joined ---\n\
             earlier entries are not shown: `zeno msg log --group review --before 41 --last 1` \
             prints the page before"
        );
    }

    /// The answer a reply picks goes at the top of its body, above any note, and as a field; it
    /// goes to whoever asked unless the reply names somebody.
    #[test]
    fn an_answer_is_the_top_of_the_reply_and_a_field_naming_it() {
        let question = msg_answer::Message {
            author: "builder".to_string(),
            options: vec!["Run it now".to_string(), "Skip it".to_string()],
            ..Default::default()
        };
        let skip = Pick { question: 4, answer: Some(2) };
        let mut post =
            msg_request::Post { body: " after lunch\n".to_string(), ..Default::default() };
        answering(&mut post, skip, &question).unwrap();
        assert_eq!(post.body, "Answer: Skip it\n\nafter lunch");
        assert_eq!(post.to, ["builder"]);
        let picked = msg_request::Answering { question: 4, answer: "Skip it".to_string() };
        assert_eq!(post.answering, Some(picked));

        let mut bare = msg_request::Post { to: vec!["critic".to_string()], ..Default::default() };
        answering(&mut bare, Pick { question: 4, answer: Some(1) }, &question).unwrap();
        assert_eq!(
            (bare.body.as_str(), bare.to.as_slice()),
            ("Answer: Run it now", &["critic".to_string()][..])
        );

        let beyond = answering(&mut bare, Pick { question: 4, answer: Some(3) }, &question);
        assert!(matches!(beyond, Err(Trouble::Refused(_))), "{beyond:?}");
        assert_eq!(pick("44:2"), Ok(Pick { question: 44, answer: Some(2) }));
        for wrong in ["44:0", "a:1", "44:", "a", ":1"] {
            assert!(pick(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn an_answer_to_zenos_own_question_is_addressed_to_nobody() {
        for author in ["@zeno", "@zeno@devenv"] {
            let question = msg_answer::Message {
                author: author.to_string(),
                options: vec!["Restart it".to_string()],
                ..Default::default()
            };
            for answer in [Some(1), None] {
                let mut post =
                    msg_request::Post { body: "please".to_string(), ..Default::default() };
                answering(&mut post, Pick { question: 4, answer }, &question).unwrap();
                assert_eq!(post.to, Vec::<String>::new(), "{author} {answer:?}");
            }
        }
    }

    /// A question's number alone answers it in the message's own words, under the `Answer:` a
    /// picked answer starts with, and an empty message answers nothing.
    #[test]
    fn a_question_alone_is_answered_in_the_messages_own_words() {
        let question = msg_answer::Message {
            author: "builder".to_string(),
            options: vec!["Run it now".to_string(), "Skip it".to_string()],
            ..Default::default()
        };
        assert_eq!(pick("44"), Ok(Pick { question: 44, answer: None }));
        let in_words = Pick { question: 4, answer: None };
        let mut post =
            msg_request::Post { body: " after the tests pass\n".to_string(), ..Default::default() };
        answering(&mut post, in_words, &question).unwrap();
        assert_eq!(post.body, "Answer: after the tests pass");
        assert_eq!(post.to, ["builder"]);
        let answered = msg_request::Answering { question: 4, answer: String::new() };
        assert_eq!(post.answering, Some(answered));

        let mut empty = msg_request::Post { body: "  ".to_string(), ..Default::default() };
        let refused = answering(&mut empty, in_words, &question);
        assert!(
            matches!(&refused, Err(Trouble::Refused(why)) if why.contains("empty")),
            "{refused:?}"
        );
        assert_eq!(empty.answering, None);
    }

    #[test]
    fn a_handover_is_waited_out_for_a_while_and_no_longer() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        for blocks in [false, true] {
            let mut patience = Patience::for_request(blocks);
            assert!(patience.allows_another(at(0), at(200)));
            assert!(patience.allows_another(at(400), at(600)));
            assert!(!patience.allows_another(at(10_000), at(10_200)));
        }
    }

    /// A request that does not wait for anything gives up on a daemon answering it slowly that
    /// it is handing over, however long each answer takes: no attempt of its was a wait that a
    /// handover ended, so none starts its patience again. One that did kept `msg read` asking
    /// for as long as the answers stayed slow.
    #[test]
    fn slow_handover_answers_to_a_read_are_not_waited_out_for_ever() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut patience = Patience::for_request(false);
        assert!(patience.allows_another(at(0), at(11_000)));
        assert!(!patience.allows_another(at(11_200), at(22_200)));
    }

    /// A daemon from before messaging decodes a `msg` request as one it does not know, and
    /// refuses it with no msg answer: the caller is told to update, not shown the refusal.
    #[test]
    fn a_daemon_from_before_messaging_is_named_as_such() {
        let request = proto::MsgRequest {
            caller: None,
            request: Some(Asked::Who(msg_request::Who::default())),
        };
        let answer = proto::Answer {
            outcome: proto::Outcome::Refused.into(),
            reason: "unsupported request".to_string(),
            ..proto::Answer::default()
        };
        let Err(Trouble::Refused(said)) = render(&request, &answer, false, false) else {
            panic!("an old daemon's refusal is a refusal");
        };
        assert!(said.contains("predates messaging"), "{said}");
        assert!(said.contains("Update Zeno"), "{said}");
    }

    /// A post another machine took and never answered may have landed there, so it exits as a
    /// daemon that hung up before answering does, not as a refusal: a script that posts again on
    /// a refusal would post it twice.
    #[test]
    fn a_post_the_other_machine_never_answered_is_unanswered() {
        let request = proto::MsgRequest {
            caller: None,
            request: Some(Asked::Post(msg_request::Post::default())),
        };
        let answer = proto::Answer {
            outcome: proto::Outcome::Refused.into(),
            reason: "devenv did not answer".to_string(),
            detail: Some(proto::answer::Detail::Msg(proto::MsgAnswer {
                refusal: "unanswered".to_string(),
                ..proto::MsgAnswer::default()
            })),
            ..proto::Answer::default()
        };
        let trouble = render(&request, &answer, false, false).unwrap_err();
        assert_eq!(trouble.code(), 4, "{trouble:?}");
    }

    /// A daemon still starting did nothing, so this exits as one that could not be reached: the
    /// same request may go through on another try, where a refusal's would not.
    #[test]
    fn a_daemon_still_starting_exits_as_one_not_reached() {
        let request = proto::MsgRequest {
            caller: None,
            request: Some(Asked::Post(msg_request::Post::default())),
        };
        let answer = proto::Answer {
            outcome: proto::Outcome::Refused.into(),
            reason: "still starting".to_string(),
            detail: Some(proto::answer::Detail::Msg(proto::MsgAnswer {
                refusal: spelling::STARTING.to_string(),
                ..proto::MsgAnswer::default()
            })),
            ..proto::Answer::default()
        };
        let trouble = render(&request, &answer, false, false).unwrap_err();
        assert_eq!(trouble.code(), 3, "{trouble:?}");
    }

    /// A wait that ran for minutes and was then ended by a handover is asked again of the new
    /// daemon: its patience is for the handover, not for the wait before it.
    #[test]
    fn a_long_wait_ended_by_a_handover_is_asked_again() {
        let start = Instant::now();
        let mut patience = Patience::for_request(true);
        let at = |ms: u64| start + Duration::from_millis(ms);
        assert!(patience.allows_another(at(0), at(300_000)));
        assert!(patience.allows_another(at(300_200), at(300_400)));
        assert!(!patience.allows_another(at(310_400), at(310_600)));
    }

    /// A member on a machine that cannot be reached is not woken yet, and says why. It is
    /// woken when the link returns, as a paused group's members are on resume, so the post was
    /// heard: exit 6 would tell its author that no answer is coming. The human there is notified
    /// once a window opens, since a window is what links the machines.
    #[test]
    fn a_member_on_an_unreachable_machine_is_named_as_such_and_hears_it_later() {
        let unreachable = |name: &str| msg_answer::Reached {
            name: name.to_string(),
            reach: msg_answer::Reach::Unreachable.into(),
            ..msg_answer::Reached::default()
        };
        let posted = msg_answer::Posted {
            group: "review".to_string(),
            seq: 7,
            reached: vec![unreachable("critic@devenv"), unreachable("@human@lap")],
            already: false,
        };
        let text =
            posted_text(&posted, false, &Shown::default()).expect("heard once the link returns");
        assert_eq!(
            text,
            "posted #7 to review\nnot woken: critic@devenv (its machine cannot be reached; it \
             sees this once it can), @human@lap (notified when a window opens)"
        );
    }

    #[test]
    fn a_hooked_post_reports_at_its_next_tool_call_and_counts_as_heard() {
        let posted = msg_answer::Posted {
            group: "review".to_string(),
            seq: 9,
            reached: vec![msg_answer::Reached {
                name: "otter".to_string(),
                reach: msg_answer::Reach::NextToolCall.into(),
                activity: msg_answer::Activity::Working.into(),
                ..msg_answer::Reached::default()
            }],
            already: false,
        };
        let text = posted_text(&posted, false, &Shown::default())
            .expect("next_tool_call counts as live reach");
        assert_eq!(text, "posted #9 to review\nat its next tool call: otter (working)");

        let json: serde_json::Value = serde_json::from_str(
            &posted_text(&posted, true, &Shown::default())
                .expect("next_tool_call json counts as live reach"),
        )
        .unwrap();
        assert_eq!(json["next_tool_call"], serde_json::json!(["otter"]));
        assert_eq!(json["woke"], serde_json::json!([]));
    }

    #[test]
    fn a_read_of_a_group_whose_home_cannot_be_reached_says_it_may_be_behind() {
        let entries = msg_answer::Entries {
            groups: vec![msg_answer::GroupEntries {
                group: "review@lap".to_string(),
                entries: Vec::new(),
                behind: Some("lap".to_string()),
                earlier: false,
            }],
        };
        assert_eq!(
            entries_text(&entries, true, false, &Shown::default()),
            "nothing unread\nlap cannot be reached now, so review@lap may be missing messages \
             posted since"
        );
    }
}
