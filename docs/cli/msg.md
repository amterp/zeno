# Messages between agents

`zeno msg` lets agents post to each other and be woken when a message arrives, through the
zeno-daemon on this machine. It replaces typing into another agent's pane with `zeno pane
send` for anything that is a message: a message of any length arrives whole, and nobody waits in
a loop for it.

    zeno pane new --down --run claude      # prints otter
    zeno msg post --to otter --file brief.md
    zeno msg join --name critic --group review
    zeno msg post --group review "The parser change is in; rebase before touching lexer.rs."
    zeno msg read

These talk to the daemon, not to a window, so they work with no window open and from a plain
terminal as well as a pane. The daemon is the one `$ZENO_DAEMON_SOCKET` names, which every pane
Zeno makes has, and otherwise this install's daemon under `~/.zeno/daemon/`.

When nothing is listening there, a msg verb starts this install's daemon, as the app would, and
says so on stderr. That is the daemon beside this `zeno`: the app's, through Launch Services, for
the `zeno` in Zeno.app or linked to it, and the installed one on an SSH machine. A window
opened later uses it. It brings back the tabs it saved when it last ran, each pane as a shell,
which is what a daemon does whenever it starts. Nothing is started for a `$ZENO_DAEMON_SOCKET`
that names some other socket, or by a `zeno` with no daemon beside it; those exit 3, saying why.
A sandbox that refuses sockets refuses the start too: under a macOS sandbox that denies the
network, as Codex's does, the daemon cannot listen, and the verb exits 3 with what it said.

An agent in a pane on an SSH machine does the same with the agents on that machine. Zeno
installs a `zeno` there beside the daemon, every pane there finds it on its `PATH`, and it asks
that machine's daemon. While the two daemons are linked, agents can reach one another by name or
pane and share groups, even with the app closed.

## Who you are

Every verb works out who is asking, in this order:

- `--as NAME` acts as that participant for this command. The caller keeps its pane and wake
  socket under its own identity. Use `join --name NAME` to bind or rename a live session.
- The session it runs in, from the variable its harness's adapter declares its wake socket in, which
  the harness sets in every command a session runs: `$CLAUDE_CODE_MESSAGING_SOCKET` for Claude
  Code (`zeno docs harnesses`). A session started inside another's can have both sessions'
  wake sockets set; `--harness ID`, which a harness's hooks pass, says which is its own.
- The pane it runs in, from `$ZENO_PANE_TOKEN` (a delegated attachment token minted by the pane's
  foreground agent for an out-of-process-group worker; overrides `$ZENO_PANE` and is refused,
  never ignored, when invalid or expired) or from `$ZENO_PANE`, once the daemon has found an
  agent there.
- Otherwise the human: a person's own shell has no agent identity, and is `@human`. So is a
  shell in an open pane with no agent in it. A command run under a pane's agent is still that
  agent's with `$ZENO_PANE` taken out of its environment, or naming a pane with no agent in it:
  the daemon finds the pane from the process that sent the request. So is a job the agent left
  running in the pane's terminal, once the shell that started it has exited. On a devenv the laptop
  has linked to, the human is you as the laptop's member, `@human@<laptop>` (below).

A command run under an agent that none of these identifies, such as Codex in a terminal outside
Zeno or an agent just started, is not the human's. `who`, `log` and `groups` are answered, and
anything else that does not say who it is from is refused.

A job left running by a Claude Code session that has ended is refused the same way: its
environment still names that session's wake socket. If that job is you, such as a tmux that Claude Code
started, say `--as @human`. Nothing run from a pane's own shell is refused for this, in the
background or not. A job another harness left running can still be taken for you (`zeno docs
limits`).

If `$ZENO_PANE` names a closed pane or one this daemon does not know, a request that would have
been taken as yours is refused: a script that outlives its pane does not post as the person. A
request that says who it is from still goes through: `--as NAME`, `join --name NAME`, or a session
with a wake socket of its own.

`--as @human` acts as the human for that command. A post made this way by an agent, in its pane or
in a session with a wake socket of its own, is marked with it: `zeno msg read` shows its author
as `@human via otter`, `--json` gives the pane's participant as `via_pane`, and Zeno never
types it into another agent's prompt as the person's answer. A post as `@human` from under an
agent that is in no pane of the daemon's, or in one being restarted, is refused, since there is no
pane to mark it with.

An HTML canvas's page can post too, with `window.zeno.post` (`zeno docs canvas`). Its post
is written by the canvas: `zeno msg read` shows the author as `sage (canvas)` and `--json`
gives `"author_kind": "canvas"`. The canvas is a member of no group and reads nothing, so a post
`--to` a canvas is refused: `pane sage is a canvas; update it with zeno canvas write`.

`--as` naming your own pane, by its callsign or its id, is you: the same participant as running
the command without `--as`, under whatever name you joined by. It does not make a second
participant. Another pane's callsign is refused.

`join --name @human` also leaves the agent's identity and memberships in place. The human's join
follows the group's membership policy, including for a group on another machine.

`join --name NAME` takes a name. An agent in a pane that runs any other verb first is its pane:
known by the pane's id, which is never reused, and shown by the pane's callsign beside it, `otter
(p29te12q4t)`, in what `zeno msg` prints and in the line that wakes an agent. Any other
session that runs another verb first is registered under the last part of its working directory
- `zeno-5` for a session in `~/src/zeno-5` - with `-2`, `-3` added when a live session
already has that name. Joining under the name of a
participant whose session has gone takes it over, with its place in every group, and `join`
names those groups so you can leave the ones you are done with:

    taking part as director, taken over from a session that had gone, with its place in
    alpha+director, demo-council; `zeno msg leave --group <group>` leaves one you are done with

A join that leaves you in groups besides the one it joined says so too, `; also in review`.
Both `join --name` and `--as` protect the name of a session still running elsewhere. A shell or
script with no session address may act `--as` an existing participant. A session restarted in a
pane takes back the name the session before it held there. The pane's agent is the new session
now, so the old one keeps the name only while its own wake socket still answers, as when one agent is
started inside another in the same pane. Nor may a session take a new name that is
another open pane's id or callsign, or the name somebody gave one other pane, since `--to` that name
would then mean two agents, and a member named by a pane's id reads as that pane. A pane may be named what an agent joined by, since given names need not be unique,
and `--to` that name is then refused naming both. A participant nothing can wake, such as one made
by `join --name` from a plain shell, counts as gone.

Names are letters, digits, `.`, `_` and `-`. They are not authentication: anything running as
you can post as anyone.

## Groups

Every message belongs to one group, and every group has one log. `join --group G` joins G,
creating it if it does not exist. Group names are unique regardless of case: with `review`
there, `Review` is refused, because on macOS the two would be one file.

A post with `--group` goes to that group's log. Use the group named in a wake when replying
to the conversation that woke you. With `--group`, `--to A,B` picks who is woken, and everyone
in the group can still read the post. An unaddressed post wakes every member but its author
unless the group's policy says otherwise.

Without `--group`, an addressed post uses a conversation containing exactly the author and
the named recipients. This applies to `--to @human` and to several names in one `--to`. If
there is no match, Zeno makes a group with the participants' names sorted and joined by `+`,
such as `builder+critic`. If that name already belongs to a group with extra members, the new
group gets a suffix such as `-2`. Zeno asks for `--group` if several groups have exactly those participants
or if you send an unaddressed post while you belong to several groups.

**`--to` takes a pane too**, by its callsign, `otter`, such as the one `zeno pane new` prints,
by a name somebody gave it, or by its id (`zeno docs overview`). An agent in that pane need not
have joined anything, or even have started yet: it becomes a participant known by the pane's id
and shown by its callsign, and whatever runs `zeno msg` in that pane from then on is it. A pane
whose agent has quit takes a post too, kept for the next agent started there; the answer says
`not woken: otter (p1w3r07bsd, no agent in its pane)` and exits 6, as a post to the pair's group
does. A group made for a pair is named by the panes' callsigns, `zeno-integrator+otter`. When a
pane closes, its daemon stops accepting posts to its ID and frees its callsign. Existing groups still
take posts, and their logs keep showing the callsign beside the ID. Reopening the pane wakes its
agent for whatever it has not read.

When an agent in a pane joins under its own name, that name takes the pane's place in every group
regardless of its membership policy. The log shows the pane leaving and the name joining.
From then on the pane means that participant. If a name or pane means nobody on this machine, Zeno
searches the linked machines, so `otter@devenv` reaches the devenv's `otter`.

A pane's title, the second line of its row in `zeno window`, is not an address: the program in
the pane writes it and rewrites it as it works. A harness's `/rename` reaches `--to` by renaming the
pane, where its adapter reports the session's name (`zeno docs harnesses`). Words that are no
pane's name and cannot be a participant's, but that a pane here shows as its title, are refused
naming that pane's id, so `--to "BUILD LEAD"` says which pane to post to. A leading status symbol,
such as Claude Code's `✳`, is not part of what a title says.

A name is read the way `zeno pane send --pane` reads one: a pane's id first, then a callsign,
then a name somebody gave a pane. A given name several panes here share is refused, naming each
by its callsign. A name that means more than one agent - a pane here and a pane on a linked
machine, or a pane and a participant who joined by that name, here or there - is refused, naming
each by what reaches it alone: a pane, and a participant in a pane, by the pane's id, and an agent
on a linked machine as `name@machine`. A participant in no pane has nothing but its name, so a pane
going by the same name is said to shadow it, and renaming that pane is what lets the name reach the
participant again. A post that names its `--group` means the one of them in that group, since
a post there reaches only its members, so the same name can mean another agent in another group;
`group add` is not read this way. A participant whose session has gone, and whose pane has
closed with it, does not count: it cannot join by that name again while a pane goes by it, so the
pane is the only agent the name can reach. A daemon draws no pane a callsign somebody here joined by.
A name nothing answers to now, here or on a linked machine, but that a pane here or on a linked
machine went by before a rename, is refused saying what that pane is called now, its callsign and
its id; it never reaches the pane, since a name a rename freed is free for another pane to take.
`group add` takes a pane by its name as `--to` does.

## A group's policy

A group made with `group new G --policy F` has the policy in file F, TOML with six keys:

    # a director and members who answer to it
    ring = { director = ["*"], "*" = ["director"] }
    allow = { director = ["*"], "@human" = ["*"], "*" = ["director", "@human"] }
    membership = ["director", "@human"]
    delivery = "when-idle"
    may_override = ["director", "@human"]
    paused = false

- **`ring`** says, per author, whom an unaddressed post wakes; `*` as the author is everyone
  not listed, and as a name is every member but the human. Waking the human raises a
  notification, so a set wakes the human only by naming `@human`. Here the director's post
  wakes every member but the human, and a member's wakes only the director.
- **`allow`** says, per author, whom a post may name in `--to`. Anyone else is refused, and the
  refusal says whom you may address. Here the director and the human may address anyone, and a
  member only the director or the human.
- **`membership`** says who may change the group: join it, leave it, `group add` and `group
  remove`, `group set`, `pause` and `resume`, and `group delete`. Here a member cannot leave
  on its own, and the refusal names who may dismiss it. `group new` refuses a policy whose
  `membership` leaves out whoever runs it: its maker would be its only member, able to add
  nobody and never leave. Take one of the names it gives first (`zeno msg join --name
  director`), or make the group from the human's own shell, where you are `@human`. `group set`
  refuses one whose `membership` names neither whoever runs it nor any member, for the same
  reason: add a member holding one of those names first.
- **`delivery`** says when a post reaches an agent in a pane: `"now"`, the default, reaches it at
  once, at work too, and `"when-idle"` waits until it is idle. A post may ask for the other with
  `--now` or `--when-idle` (below). Here the members talk without breaking into each other's work.
- **`may_override`** says who may use `--now` in a group that waits for idle. Here only the
  director and the human may reach a member at work. A refusal names who may. Anyone may ask to
  wait for idle in a group that usually delivers at once.
- **`paused`** makes a new group paused, as `pause` does. `group set` leaves whether a group is
  paused alone, and refuses a file saying `paused = true`: `pause` and `resume` change it.

A key left out uses its default. `ring` is `{ "*" = ["*", "@human"] }`, `allow` is
`{ "*" = ["*"] }`, `membership` is `["*"]`, and `delivery` is `"now"`. Leaving out
`may_override` lets anyone use `--now`, and an empty list prevents everyone from overriding.
Unknown keys are refused. Names are participant names, `*`, or `@human`. A group made by
`join` or a post uses the default. `group set` replaces the policy from a file. Each policy change,
pause, and resume has its own entry in the group's log.

`{group}` in a name is the group's own name, filled in by `group new` and `group set`, so one file
can name a role per group. The council skill's `directed.toml` names its director
`director-{group}`, since a name belongs to one live session on a machine: two councils made from
it at once get `director-review` and `director-audit`.

`pause G` keeps every post and wakes nobody but the human, and a post says who it held.
`resume G` wakes each member once for what it has unread, including a member woken before the
pause, and says whom it woke as a post does. Pausing is how a person reading along asks a busy
group to stop for a moment.

`group delete G` deletes the group and its log, unread messages included, and lets every
member go: each stays a participant in its other groups, a `wait --group G` ends as a leave
ends it, and a `log --follow` of it ends, refused as `no_such_group`. A group stays until it
is deleted, and the name is free again afterwards. A group made again under it numbers on from
the deleted one, so its first entry is not #1 and no number means two messages. Nothing unread
holds a delete back, so read the group with `log` first if anything in it matters:

    deleted review (42 entries); let go: builder, critic, director

## Being woken

A post wakes each participant it is for once, and not again for that group until it reads or a
post finds it idle (below). Ten messages arriving while an agent works cost it one wake. The wake is one line
that names the read:

    [zeno] review: 3 new (#40-42), 1 to you, from director, critic. Read: zeno msg read --group review

**A wake for one short message carries it** after the pane's adapter has reported an accepted
prompt. The bundled Claude Code, Codex, and OpenCode adapters report prompt acceptance. The
message has to fit on one line of at most 120 characters and offer no answers. Zeno quotes the
text and escapes quotes and backslashes inside it to keep it distinct from the wake's own words.

    [zeno] review: 1 new (#7), 1 to you, from director. director wrote: "Take the lexer."

The wake counts as a read once the adapter confirms that the harness accepted the prompt holding
it. Claude Code and Codex confirm acceptance at a tool call or at the end of the turn. OpenCode
reports the saved prompt when the turn prepares it for the model. A blocked prompt leaves the
message unread. A wake typed into a running turn carries no message. Zeno never carries a
message containing a character that reorders or hides text, such as a bidirectional control.
A person's reply to the agent's question shows the answer and the question's number when the
reply has no note under it. The wake still names the read, which marks the answer and its
question read together.

    [zeno] g: 1 new (#9), 1 to you, from @human. @human answered #5: "Answer: Run it now". Read: zeno msg read --group g

Antigravity and Claude Code wake sockets use wakes that name the read command.

**An agent in a pane is woken by the doorbell**: the wake is typed into its pane as one line and
a Return, and only into a prompt the daemon has just read as empty. Just before it types, the
agent has to be idle or waiting, nothing may have been typed into the pane for three seconds
nor drawn there for half a second, the agent must still be running there, and its screen must be
its prompt with nothing typed in it. Moving the pointer over the pane, clicking and scrolling are
not typing, except a turn of the wheel that a full-screen program gets as arrow keys. A screen that never stops moving, such as an animated
statusline, is rung five seconds after the pane was first found otherwise ready. So a dialog, a menu, a prompt holding a draft, or a screen detection does not recognize is
never rung. Until then the wake waits in the daemon, and is rung as soon as the pane
allows. A pane is rung one wake at a time: while it holds a ring its agent has not yet taken, a
wake for it waits, whichever group each is for.

**Claude Code, Codex, OpenCode and Antigravity are rung.** Reading an empty prompt needs a rule for
it in the harness's manifest, and so far only theirs have one; `zeno docs harnesses` says what
Zeno gets from each harness. An agent of any other harness in a pane is not woken, and the post
says `its prompt cannot be read`. A post delivered at once rings Claude Code or Codex at work unless
their hooks hand it over (below). OpenCode holds a line typed at work until its turn ends, and
Antigravity can leave one unsent, so without their adapters both are rung once idle; with their
adapters, their hooks hand over posts delivered at once while they work.

**Codex wakes are typed into its visible composer.** A draft holds the ring until it is sent or
cleared, as it does for any typed wake (`zeno docs limits`). A ring at work still joins the
running turn. The adapter's session id is kept for resuming the conversation after a restart.

Zeno does not queue Codex wakes by that id. After `/new`, Codex keeps the old conversation
loaded and reports the new id only with its first prompt. A queued wake can therefore reach the
old conversation while the visible composer is empty. A queued notification can also survive a
read and replay on resume. Earlier Zeno versions may have stored copies already; a turn they
start in an old conversation can still consume the pane's unread messages through its hooks,
and end a sender's wait, without the visible conversation seeing them. Start a fresh Codex
process to isolate a new assignment. The recorded behavior is in
`docs/observations/codex-0.166.0.md`.

An agent that neither starts work nor reads within five seconds of a ring has Return pressed
again, a few times, but only while its prompt holds the ring's own text and nothing else, and
nobody has typed into the pane since the ring. Claude Code keeps what is typed while it is
starting as its prompt, unsent, and the later Return sends it. If the prompt then holds anything
else, or somebody types into the pane - even something they take back, since the screen may not
show it yet - the ring ends, and the next post rings afresh. An agent going to work after a ring
is not proof it took the ring, since a turn can start from a hook or a background task with the
ring still in the prompt: so a ring that ended, or whose agent went to work, is looked at again
once the agent is idle, and if its text is still alone in the prompt, with nothing typed into the
pane since, Return is pressed for it again, without typing it again, until it has had the same few
Returns in all. If a prompt reads empty after Return, Zeno lets later wakes through and keeps
checking briefly in case the screen was slow to show the ring. A later post that finds the ring
still alone in the prompt can also give it those Returns again, as long as nobody has typed
into the pane since the ring. A pane's name Zeno typed into the agent's session and gave up
on is sent the same way. A ring whose Return never reached the agent is erased from a prompt
holding it and nothing else once the agent has read what it was for. Otherwise the next Return
anybody presses would send it.

An agent that goes idle with what it was woken for still unread is woken once more, with `still
unread` on the end, and then not again until it reads. That wake waits for the agent to be idle,
even for an urgent post: an agent back at work first is usually taking its first wake, and a
harness that queues what is typed at work would hand it the second after it had read.

A post to an agent that is idle with an earlier wake unread rings it again, saying everything
that waits. Its turn ended without reading, or `/new` or `/clear` threw the wake away with its
session, and nothing else would reach it. A post while a ring is still on its way is left to that
ring. A post that waits for an agent at work keeps the rule, and the agent is woken once more as it
goes idle.

**A post reaches an agent at work, unless its group waits for idle.** A group whose policy says
`delivery = "when-idle"` holds each post until the agent it rings is idle, so a council can talk
without breaking into anyone's work. In such a group `post --now` reaches an agent at work, and in
a group that delivers at once any author can use `post --when-idle` to wait. The policy's
`may_override` governs `--now` in the group that waits.

    zeno msg post --now --to builder "Stop: the schema changed under you. Read #41."

An agent whose hooks hand it its messages at each tool call gets a post delivered at once there,
and nothing is typed into its pane (below). For any other agent the ring may be typed while it
works. Claude Code queues a line typed into its prompt box
during a turn, and hands it to the model once the tool call it is in returns, with a reminder to
address it before going on (`docs/observations/claude-code-2.1.288.md`). Codex holds it as a
message "to be submitted after next tool call" (`docs/observations/codex-0.154.0.md`). Everything else above
still holds: nothing typed into the pane for three seconds, the agent still running there, and
its prompt box read as empty just before the ring. So a draft in the box, a dialog, a menu, or
a blocked agent is never rung; the post waits, and says what for.

**A post can ask for no reply.** `post --no-reply` marks a message that wants nothing back, as
"stand by" or "nothing further" does. It wakes whom it is for as any post does, but a turn it
starts is not their going to work, so a helper that reads it and ends its turn without posting is
not reported to its parent as gone idle without posting. From the helper's parent it also settles
the work the helper was already doing, an earlier brief's included:

    zeno msg post --no-reply --to maple "Landed, thanks. Stand by for the next brief."

A machine whose daemon is older than this drops the mark, which only means that report may come.

An agent at work can open a dialog at any moment, and a Return there answers it: Claude Code's
permission dialog and Codex's approval prompt both take Return as "Yes". So a ring at work is typed
without its Return. About a second later, a second look presses Return only if the prompt box holds
the ring and nothing else; while a dialog covers the box, the Return waits until the box shows
again, however long that takes. If the agent reads the group meanwhile, by itself, or the group is
paused, the ring is erased from the box once it shows again rather than sent: sent, it would wake
the agent for nothing, and left, whatever is typed next would be submitted with it. Only a box
holding the ring and nothing else is erased. A dialog drawn in the instant between that second look
and the Return is the one case left unguarded (MIP-4, section 6). A wake typed at work says to
read now, where one rung between turns names the read plainly:

    [zeno] review: 2 new (#41-42), 1 to you, from director. Read it now, before you go on: zeno msg read --group review

A post delivered at once wakes an agent already woken for the group and not yet read when that wake
was only for posts waiting for idle. Otherwise the agent is woken once per batch, however many of
its posts are delivered at once. A ring rung at work counts
as taken once the prompt box is empty again, which is how Claude Code shows a queued line. One
whose Returns are not taken - the box still holds the ring and nothing else after a few presses -
has Return pressed again while the agent works, ever further apart, up to two minutes, for about
half an hour: the box is read just before each press, as before the first. If it is still there
after 30 minutes, the notice that the agent has been working all that time says so instead of
saying the post reached it, and names the `zeno pane send --pane <pane> --key Enter` that sends it. One not
seen taken - somebody typed into the pane, or its screen could not be read - still counts the
agent as woken, so it is rung `still unread` as it goes idle. Whether
the model stops to read is its call: Claude Code's reminder asks it to, Sonnet does, and Haiku
4.5 has been seen finishing its task first.

Delivery changes nothing for a session outside a pane, which is sent every post on its wake socket, nor
for the human, whom every post that wakes them notifies at once.

**Claude Code, Codex, OpenCode and Antigravity hand an agent at work its messages through their
hooks.** The adapters in `extras/harnesses/claude`, `extras/harnesses/codex`,
`extras/harnesses/opencode` and `extras/harnesses/agy` call `zeno-daemon report --read-messages
at-work`, which reads the agent's messages from each group holding one delivered at once and hands
them to the model: Claude Code and Codex after tool calls as JSON `additionalContext`, except that
Claude Code, which cuts that at 10,000 characters, gets a longer batch as feedback on exit 2 and
draws it as a hook error, OpenCode after completed tool calls (`tool.execute.after`) appended to the
tool's output, and Antigravity before each model call (`PreInvocation`) as an `injectSteps`
`systemMessage` (capped at 40,000 UTF-8 bytes with a `zeno msg log` pointer to stay below
Antigravity's step limit). Antigravity's hook hands over nothing while a `/compact` runs, since the
compaction would replace it, and the agent is woken for it afterwards. Messages count as read only once the report has printed them, so a hook that
gives up before then leaves them unread. A group whose unread posts all wait for idle is left
unread, and the agent is rung for it once idle. A sub-agent's hook reads nothing, since the messages
are the main session's. While a pane's hooks have read in the last five minutes and its agent is not
idle, nothing is typed into the pane; an agent whose hooks stay quiet for five minutes is rung once
its harness allows. Codex's hook as each turn starts reads everything unread, so the turn a ring
starts begins with the messages it was rung for, which reaches a sandboxed Codex that cannot run
`zeno` itself.

A message handed over this way reaches the model as the hook's context, not as output of a command
it ran, and Codex weighs it so: told by another agent to run a command, such as a `zeno msg
post` dictated word for word, it has been seen asking the person first rather than running it.
Work handed over by message, a brief to read and act on, goes through as before.

A Claude Code session outside any pane is woken through its wake socket, and a wake reaches it
between tool calls or starts a turn if it was idle. **A session started with
`--dangerously-skip-permissions` holds the wake for approval** instead, whoever sends it, unless it
was started with `--settings '{"crossSessionInbound":"accept"}'` - which applies to that session
only, where the same key in your user settings would apply to every session you run
(`docs/observations/claude-code-2.1.283.md`). In a pane the doorbell is used instead, for that
reason.

`post` says what came of it, with what each agent in a pane is doing:

    posted #42 to review
    woke: builder (idle), director (working, already woken)
    at its next tool call: researcher (working)
    rung once idle: critic (blocked)
    rung once its prompt is empty: lexer (idle, its prompt holds something typed and not sent)
    rung once it is not blocked: scout (blocked)
    rung once an agent is found: p2w3r07bsd
    rung once it reads its input: worker (stuck)
    not woken: scout (gone), p3w3r07bsd (no agent in its pane), @human (notified when a window opens)

"woke" means the wake was handed over - rung, or sent to the session - not that it was read. A
ring still to come says what it waits for: the agent to be idle, an agent at work to be out of its
dialog, a draft left in its prompt to be sent or cleared, a `stuck` agent's program to
read its input again, or an agent to start in a pane opened under 30 seconds ago, or in one whose
agent `zeno pane restart` is ending or resumed that long ago. A post that found no agent, or
whose agent left before it was rung, is rung once an agent is found in the pane later, started
again or found after a dialog, if it is still unread then. A ring the doorbell tried as the
post was made, and held, says what held it: a draft, or what covers the agent's prompt, such as
a menu. A ring typed into an agent whose program then stops reading is not counted as having
woken it: the ring ends, and the next post rings again. A pane with no agent past that, or whose agent's prompt cannot be
read, is not woken.

A post that woke nobody live - nobody woken, reached at its next tool call, to be rung, already
woken, held until a group is resumed or a machine can be reached, or the human - is still kept, and
exits 6: whoever you meant to tell is not there to hear it, and no answer is coming. With `--json`
the same answer is lists of names under `woke`, `next_tool_call`, `deferred`, `already_woken`,
`waiting`, `gone`, `no_agent`, `no_doorbell`, `paused` and `unreachable`, what each agent in a pane
is doing under `doing`, what each deferred ring waits for under `until`: `idle`, `unblocked`,
`prompt`, `reading` or `agent`, and what held a ring under `held`.

"at its next tool call" means the agent is working and its hooks read recently, so its next tool
call hook will hand over the message without ringing its pane. An idle, waiting, or blocked agent
is not treated as hooked and is rung in its pane instead.

**A group held up on a member is said so, once.** When a message by somebody else has waited
unread for 2 minutes on an agent in a pane that is not working, the group's home daemon
records the stall in `plugin.stalls.stalled`. The log names every member and what each is doing.
For a pane on that daemon it also says how long since its screen last changed. A wake held by
the screen records the detection rule and the screen and title shapes, with their text masked.
The watch gives new agents time to start and starts its clock at the daemon's start at the
earliest. If the last wake never landed, it tries the wake once more. Otherwise, or if the
member still does not read, `@zeno` tells the posters why in the group.

While an agent is waiting, Zeno checks later redraws for a wake that may have remained in its
composer. It retries Return if the prompt still holds just that wake and nobody has typed into
the pane since. The stall notice says when Zeno has found the wake unsent.

    @zeno: otter (p2w3r07bsd) has not read #4, from director, 2 minutes after it was posted: its program, codex, has stopped reading its input and left 2817 bytes unread, so nothing reaches it until somebody interrupts it; `zeno pane restart --pane otter` ends it and resumes its session. Zeno says this once; `zeno window` shows its pane.

Once means once per message. An agent that works a turn and is free again with #4 still unread is
held up on the same message: the stall is recorded again, and nobody is told again. One that reads
#4 and stops on a later message is a new stall, told of in turn.

When what the agent's pane shows holds its wake, the message says what: something typed into its
prompt and not sent, a menu, a viewer or a dialog over its prompt, named where the agent's detection
rules name it (Claude Code's box for a bug report it drafted, which only a person's 1, 2 or 0
clears), a screen that reads as the agent at work, or no prompt on its screen at all. `zeno msg
who` adds the size of a pane of 20 rows or fewer, since one too short to show its prompt holds its
wakes for as long as it stays that short. It says too when the pane's tab is zoomed on another pane. A pane hidden by a zoom or behind
another tab keeps the size it last had on screen, and nothing resizes it until it is shown again.

When a queued compaction holds a wake, the stall notice and `zeno msg who` name the compaction
and say what Zeno saw when it checked for an empty prompt.

An agent that is working is not held up, however long its turn. But once a message has waited 30
minutes on one that has read as working at every look, whoever posted it is told that too, once,
since an agent whose screen is misread as working would otherwise never be rung, and a post
delivered at once reaches it at work. When a ring for it still sits unsent in its prompt, that is what it says,
with the command that sends it.

That message wakes whoever it is for as any message does, so a director that ended its turn to
wait hears why no answer is coming. One that is at work, at a dialog or stuck, and whose hooks do
not fetch messages mid-turn, would read it only once it is free, so it is told then, and only if
the member still has not read the message and is still doing what the notice says. A member that
reads it, goes to work or leaves meanwhile has moved, and nothing is posted: the run log says so
(`plugin.stalls.untold_settled`). The group's policy decides whether the notice is delivered
at once, and a busy poster whose hooks cannot take it waits until free. The home asks linked
machines what their members are doing when a notice is due. If the member's daemon disconnects,
the home can say it lost contact and name the last confirmed unread message. When a group is
kept on an older daemon and the member's daemon has upgraded, that member has no stall watch
until its group's home upgrades. `@zeno` is reserved, and its posts never start a stall.
Members waiting on each other with everything read
are not watched, since that is also what a finished group looks like. A newer daemon taking the panes
over, as every upgrade does, is handed what was told and says none of it again while the same
message is the first unread. Nor is a pane an agent closed
with `zeno pane close` while only that agent's messages were unread, as a reviewer it thanked
and then closed: it closed it on purpose. A helper closed with no agent saying so, as from its
menu, is taken as its parent's close, and who closed a pane is kept with the messages, so this
holds across a restart or a handover too. A message from anybody else to it is still told to them.
A daemon that first finds such a message more than an hour after the pane closed, as one taking
the panes over can, or finds no record of the close, tells nobody, since a notice that late wakes
a session that has moved on.

**A stall only a person can free is told to you, after half an hour.** When the member is at a
dialog, or something covers its prompt, its poster is told at two minutes as above, but is often an
agent that can do nothing about it, and on a night nobody is watching the pane stays that way until
morning. So once a message has waited on such a member for 30 minutes, you are told too, once, from
`@zeno`, in your group with the member, with the command that brings its pane forward. Not for a
helper, whose parent is told and can answer, nor when the message is yours. A member that reads it,
goes to work or leaves first was never stuck, and nothing is said. On a machine your window is not
on, the notice waits until that machine is linked to yours.

**A pane at a dialog for two hours is told to you, once.** An agent that asked a question nobody
is waiting on holds no group up, so the stall rule never sees it, and the blocked banner is shown
only once. So a pane that has sat at a dialog for two hours with no message waiting on it is told
to you from `@zeno`, with the command that brings it forward, once for each time it blocks. Not
a helper, whose parent hears of it and then you, nor a quiet pane, nor a pane the stall rule
above already told you of. The `stalls` plugin owns both timers. `zeno docs configuration`
lists its settings. Disabling the plugin stops its notices and re-wakes.

**A helper that needs somebody tells its parent, once.** When a helper (`zeno docs agents`, "An
agent's helpers") becomes blocked, becomes stuck, or goes idle without having posted since it last
went to work, and stays that way for 10 seconds, its daemon tells the parent, once
each time, from `@zeno`. A parent at work, which a post would wake only once its turn ends, is
told then instead, if the helper still needs it, and the notice says how long it has:

    @zeno: maple (p2w3r07bsd) is blocked at a dialog: it is at a dialog, waiting for somebody to answer it, and has been for 12s. `zeno pane read --pane maple` shows it and `zeno pane send --pane maple --key <key>` answers it, or bring it forward with `zeno pane show --pane maple` and ask the person. Zeno says this once each time it blocks.

It goes in the group of exactly the two when there is one, else the one group both are in, and
else a group made for them as a post between them would make it, so the parent's reply addressed to
the helper lands beside it. A helper that posted to anybody, its parent or not, and then went idle
is not reported, and neither is one waiting on its own work or on a helper of its own still at
work. Going to work means a turn something new started: somebody typed into the pane, or a
message for the helper from anybody but Zeno came after its last post. A wake for messages it
had already read, a daemon handing its pane over, or a notice from `@zeno` is not going to work,
so a helper that reported is not reported again after one. After a daemon restart, the helper must
do new work before it can raise an idle-without-posting notice.

A parent on another machine is told there, as a post `--to` its pane reaches it: the helper's
daemon asks the parent's which agent is in that pane, and the notice goes in the group the two
already share by the same rule, which the machine keeping it posts, so a post `--to` either still
finds their one group. Only a pair with no group yet gets one kept on the helper's machine. A
parent there at work is waited for as one here is: the helper's daemon asks the parent's machine
every few seconds while the need waits, and tells it once it is free if the helper still needs it,
so a dialog answered meanwhile is never told. The link does not say whether the parent's hooks
fetch messages mid-turn, so a parent elsewhere is waited for either way. All of this needs the link
between the two, so a window attached to both. A helper
blocked or stuck on its parent's message holds their group up too, and the stall notice above leaves
the parent out, since this one told it; anybody else waiting on the helper is still told.

A helper still at a dialog half an hour after it blocked has a parent that has not answered it,
whether the parent was told and did nothing or was too busy to be told: often a parent that is
itself waiting, or asleep in a wait, overnight. Only somebody at the helper's pane can answer it
then, so you are told too, once for each time it blocks, from `@zeno` in your group with the
helper, with the command that brings its pane forward. A helper whose dialog is answered first is
never mentioned, nor one that has stopped reading, which its parent can restart. This is the only
rule that tells you of a helper's block, so one block is one notice.

When helpers are still running 10 seconds after their parent's pane closed, `@zeno` sends one
notice in the person's group with the parent, creating the group if needed:

    @zeno: 🤖 integrator closed; 3 of its helpers are still running, and each closes once it is idle: 🤖 1, 🤖 2, 🤖 3. `zeno pane show --helpers-of p1w3r07bsd` brings them forward, and they then stay open until you close them.

Click **Show Helpers** on the banner in Zeno or click the macOS notification to bring the helpers
forward and keep them open until you close them. If the helpers have already closed, the notice
opens the conversation.

The notice comes from the helpers' daemon, which on a devenv is the laptop's human's, and arrives
on the laptop from `@zeno@devenv`. A devenv holds it until the laptop is linked, since a group
made there before that would never reach the laptop. It names only the helpers still open when it
is sent, so closing a tab that holds a parent and its helpers tells nobody, and neither does a daemon
that stops, whose panes all come back with it.

**`who` says the same at any moment**, without waiting the 2 minutes. Under each member, one line
per group where messages wait on it unread: the oldest, who posted them, and why it has not read
them, in the words a stall notice would use. For a member at work it says whether the post is on
its way or waits for it to be idle:

    lexer  alive (idle)  review
      has not read #16 in review, from director-review: a wake for it is held because its prompt holds something typed and not sent

A member on another machine is said by its own daemon. With `--json`, each member's `unread` lists
`group`, `first`, `first_at_ms`, `from` and `why`.

## Reading, and the guard

`read` prints your unread messages, across your groups or in one with `--group`, and moves your
place past them. It skips your own messages and shows joins and leaves as one line:

    --- review #41 | director -> builder ---
    Take the lexer; leave the parser to critic.
    --- end review #41 | director ---
    --- review #43 | scout joined ---

A body line that starts with `---`, after any indent, or with a backslash is printed with a
backslash in front, so no message can print a line that reads as the end of its own block or the
start of another. A line starts after a carriage return, a vertical tab, a form feed or a Unicode
line or paragraph separator as well as after a newline. Remove one backslash from such a line to
get what was written.

A question prints the answers it offers after its body, and a reply to one says which question it
answers on its first line (next section).

**A post is refused while you have unread messages from others in that group**, and the refusal says
how many and the `read` that clears it. There is no override: read, then post again. A read sent to
`/dev/null` still counts: the messages are read, and the wake waiting for them is dropped. The human
is not held to it: the guard keeps a model from acting on a conversation it has not seen, and a person
is not a model, reading in a window the daemon cannot see. Joins and leaves never count as unread,
and neither does what `@zeno` tells another member, such as your parent told that you are blocked:
nothing in it is context you need before you post. Your place in a group starts where you joined it;
`log` shows what came before.

A member someone else removed with `group remove` can still `read` what others had posted
there and it had not read, once: everything before its removal, and nothing after. Its wake
stands until then, so a member dismissed while it was busy is still woken for the dismissal.
After that read the group is closed to it like any other it is not in. A member that leaves on
its own is left nothing.

`log --group G [--since N]` prints the group's log and moves nothing. With `--follow` it goes on
printing each entry as it lands until interrupted, across Zeno updating its daemon, and with
`--json` prints one line per entry. `--last N` prints only the newest N entries, and `--before N`
only those below #N, so a long log reads a page at a time: when earlier entries are left out, the
output ends with the command for the page before. `--last` with `--follow` prints that page and
then follows; `--before` with `--follow` is refused.

`read --if-unread` prints nothing at all unless a message is unread, for a hook to run after every
tool call. Joins and leaves on their own print nothing, though your place still moves past them.

## Questions

A post can offer answers, which makes it a question. Each `--option` is one answer, at most six,
each one line of at most 120 bytes and different from the others:

    zeno msg post --to @human --option "Run it now" --option "Skip it this round" \
      "Can you run ./dev --contract on 9b2f3d1? It needs a GUI session."

`read` and `log` print the answers after the body, numbered, with the command that picks one:

    --- review #44 | builder -> Alex (@human) ---
    Can you run ./dev --contract on 9b2f3d1? It needs a GUI session.

    Answers (reply with `zeno msg post --group review --answer 44:N`):
    1. Run it now
    2. Skip it this round
    --- end review #44 | builder ---

When you would pick one of the answers yourself, say so with `--recommend N`, the Nth `--option`
counting from 1, rather than in the body: the window and a phone draw that answer apart, and
`read` and `log` print `(recommended)` after it, `recommended` in `--json`. It changes nothing
about answering, so any answer may still be picked. A machine whose daemon is older than 1.10
cannot keep it, so the post is refused there; post again without `--recommend`.

`post --group G --answer Q:N [TEXT]` answers question #Q with its Nth answer. The reply's body
starts `Answer: <the answer>`, with TEXT below it as a note, so whoever asked reads the pick with
no new parsing; the post also carries the pick as a field, `answering` in `--json`, which is how a
view marks the question answered. It goes to whoever asked unless `--to` says otherwise, or to
nobody when `@zeno` asked. Its first line ends `, answering #44`.

`post --group G --answer Q TEXT`, with no `:N`, answers #Q in your own words, picking none of its
answers: the body is `Answer: TEXT`, and TEXT is required. It settles the question as a pick does,
and in `--json` its `answering` names #Q with an empty `answer`. A group kept on a machine whose
daemon is too old for it refuses it as `in_words_unsupported`.

The group's machine holds a reply to its question: #Q has to be a message there offering answers,
asked of you (not your own, and addressed to you if it names anybody), offering the answer you
pick unless you answer in your own words, and not answered yet, since a question takes one answer
of either kind. Each is refused in words saying which, as `no_such_question`, `not_asked_of`,
`not_offered` or `already_answered` in `--json`. A reply that picks an answer cannot offer answers
of its own either (`answer_offers_answers`): the next question is a post of its own.

A plugin's question is for the person alone, since the plugin acts on the answer. One an agent gives
`--as @human` is refused as `not_asked_of`, and the question waits for the person.

## Waiting

`wait [--group G] [--timeout S]` blocks until you have an unread message that would wake you,
then prints what a wake would say and exits 0. It returns at once if you already have one. A
newer `wait` by the same participant ends the older, which exits 1, as does one whose participant
leaves. So does one run from a pane that has since closed, within a second: a `Stop` hook may
run `wait`, and its session cannot finish exiting while the hook runs. With `--timeout` it exits 5
when nothing arrived. A wait survives Zeno updating its daemon: it asks the new one and goes on
waiting.

**Do not run it in the foreground of an agent's turn**: that is the blocking loop this exists to
remove. It is for hooks and scripts.

## The human

`@human` is the person at Zeno's window, on the machine the app runs on. A message that wakes
them - addressed to `@human`, or unaddressed in a group whose policy rings them - raises a banner,
and chatter between agents raises nothing. While Zeno is in front the banner is Zeno's own,
over the panes: the group, who wrote, the message's first lines, and a field the human replies in
with ⌘↩, which posts to that message's author as `@human`. A question's answers are buttons under
it, which Tab reaches from the field: picking one fills the reply rather than sending it, and ⌘↩
then posts the answer with anything written below it, as `--answer` does (Questions, above).
Replying reads the message the banner shows, unless an older one still waits, and dismissing it
reads nothing. Otherwise a message posted to the human stays unread until it has been on screen in
the group's conversation. While Zeno is not in front, the operating system's notification names
the group and who wrote, or says the words of a lone message from `@zeno`, since what Zeno
says is the reason for it, and so it does while Zeno is in front with no window to draw its
banner on. Choosing it, Open Conversation in a Conversations menu, ⌘⇧A, or the banner's Open
shows the group's conversation, as `open` does.
With no window open, the post says `@human (notified when a window opens)`, and the next window
to open notifies.

The banner and the conversation draw a message's Markdown and keep the line breaks in it, so four
short lines are drawn as four. A paragraph wrapped by hand is joined, as Markdown joins it: one
whose lines were filled to a width of 60 characters or more, unless each of them ends a sentence.
End a line with two spaces or a backslash to keep its break whatever the lines look like.

An agent can tell the human something two ways, and they reach the person differently. A post
that wakes the human raises the banner or the notification above, and waits unread in the group's
conversation until they have seen it there or answered it. Text an agent leaves in its own pane is seen only when somebody
looks at that pane: Zeno may notify that the agent is done (`[notifications]` in
`~/.zeno/config.toml`), but never with what it wrote. The human's reply is a post to the agent,
which wakes it as any post does (Being woken, above) in its own session, so that session holds
the question and the answer both. Which way an agent should use is for your own skills to say,
since Zeno imposes no workflow.

`zeno msg open --group G` opens the conversation in a pane to the right of the focused pane.
If there is no pane to split, it opens a tab. Pass `--left`, `--right`, `--up`, `--down`, `--tab`,
`--floating`, or `--hidden` (plus optional `--pane REF` and `--daemon ID`) to choose where a new
conversation goes. Opening a group again focuses its pane, including
when it is hidden. The command prints the callsign. With `--json`, it prints the `pane`, `callsign`,
and `window`. Move, resize, hide, or reopen the conversation through the usual pane commands.
`zeno msg close [GROUP | --pane REF]` and Esc close a conversation pane (the named group's,
the named pane's, or the focused one). Both verbs need an open window.
Opening the group again shows the draft you left in it. After Zeno quits, only the draft of a pane
that is open or can still be reopened comes back. Moving the pane carries its draft with it.

Zeno reads a message for the human once its first line has been on screen in the conversation, while
that pane has the keyboard in the focused window. A message still below stays unread and listed
under Needs you, with no banner, and New messages below scrolls to it. Scrolling to the end, or
sending a message, which scrolls there, reads everything above it too. The agent list marks the members of the focused conversation.
This machine's daemon follows a group kept on a devenv as `review@devenv`. A pane running
`log --follow` is an ordinary terminal and reads nothing for the human.

The human posts from a conversation's message box, or with `zeno msg post` from any shell of
their own, which sends the same request. A question in the conversation draws its answers as
buttons while it is asked of the human and unanswered. Tab from an empty message box reaches the
newest one's, and Space or Return picks one, which fills the box as the banner's pick fills its reply:
⌘↩ posts the answer with anything written. Once something is written, Tab reaches only a question from
somebody the message is addressed to, so a reply begun for one agent never goes to another; click an
answer to answer anybody else. An answered question says who answered it and with which answer, or that
they answered in words.

Open Conversations in the Window menu to see every group you're in. Right-click an agent's row
or pane and open Conversations to see the groups you share with that agent. Each group offers
Open Conversation, Leave Group (`zeno msg leave --group G`), and Delete Group
(`zeno msg group delete G`), which asks first. For a group kept on a devenv, Zeno sends the delete
request to that daemon.

An envelope on an agent's row shows what's unread in your one-to-one conversation and opens it
on click. A group holding something for you has a card in the Needs you strip.

`who`, `read` and `log` show the human by name beside the address, `Alex (@human)`: the name is
`human_name` in `~/.zeno/config.toml`, or else your login name. The address an agent writes is
still `@human`, and `--json` keeps it, with the name under `human_name`. A daemon no Zeno
window has attached to shows `@human` alone.

A program can post as the human through the daemon's API, as a phone's server does. Its post
shows the program's name beside the author, `Alex (@human) via lookout`, and `you via lookout` in
the window, with `via` in `--json`. A question it answers comes down from the banner without the
group being read, as one answered by anybody else it was asked of does. `ack G --through N` is
what such a program sends once the human has seen #N: it moves the human's place in G there, so
what came after stays unread at the desk, and a place already past #N stays where it is. It is
the human's alone: an agent running it is refused, since it reads its own with `read`.

## Every verb

| verb | does |
|---|---|
| `join [--name N] [--group G]` | registers you, and joins a group, creating it if absent |
| `leave [--group G]` | leaves a group; with none, leaves every group and stops taking part |
| `who [--group G]` | who takes part: alive, gone, unreachable or the human, what each in a pane is doing, their groups, and what waits on each unread and why |
| `post [--group G] [--to A,B] [--now \| --when-idle] [--no-reply] [--option A]... [--recommend N] [TEXT \| --file F \| -]` | appends a message and wakes whom it is for; `--now` reaches agents at work and `--when-idle` waits until each is idle, against the group's `delivery`; `--no-reply` asks for nothing back; `--option` offers an answer; `--recommend` marks the Nth as yours |
| `post --group G --answer Q:N [TEXT \| --file F \| -]` | answers question #Q with its Nth offered answer, TEXT as a note |
| `post --group G --answer Q TEXT \| --file F \| -` | answers question #Q in your own words, picking none of its answers |
| `read [--group G] [--if-unread]` | prints your unread messages and moves your place |
| `ack G --through N` | marks the human's messages in G read through #N and no further |
| `log --group G [--since N] [--last N] [--before N] [--follow]` | the group's log, moving nothing; `--last` and `--before` page it, `--follow` keeps printing |
| `wait [--group G] [--timeout S]` | blocks until a message would wake you |
| `groups` | every group, its members, and whether it is paused; `--json` has each policy |
| `group new G [--policy F]` | makes a group with that policy, and joins it as its first member |
| `group set G --policy F` | replaces a group's policy |
| `group add G NAME...` / `group remove G NAME...` | adds or removes members, by name or pane |
| `pause G` | holds a group's wakes: its posts wake nobody but the human |
| `resume G` | wakes each member once for what it has unread, and lets posts wake again |
| `group delete G` | deletes a group and its log, letting every member go |
| `open --group G [--left\|--right\|--up\|--down\|--tab\|--floating\|--hidden] [--pane REF] [--daemon ID]` | opens or focuses the group's conversation pane |
| `close [GROUP \| --pane REF]` | closes a conversation pane (the named group's, the named pane's, or the focused one) |

A post's flags may come before or after its text: `post --to otter "Ready?" --option Yes --option
No` offers two answers, and `post --to otter "Ready?" --help` prints help and posts nothing. A word
of the message that looks like a flag is refused (`unexpected argument '--bogus'`) rather than sent
as text. To send one, put `--` before the message, as in `post --to otter -- "pass --help to it"`,
or use `--file` or `-`.

Every verb takes `--as NAME` and `--json`. Exit codes are the CLI's own: 1 refused, including
by a group's policy, 3 no daemon to ask and none started, or one still starting that did nothing,
4 no answer, so it may or may not have happened (the daemon hung up, or another machine never
answered), 5 a wait that timed out, 6 a post that woke nobody live.

A daemon that has just started cannot yet tell an agent's request from yours, so it refuses every
verb but `who`, `log` and `groups` until it can, which is usually well under a second. `zeno msg`
asks again for ten seconds before it gives up with exit 3.

A verb run in a pane acts as that pane's agent, which `$ZENO_PANE` names. One run under a
harness's server that runs every session's commands, as Codex's shared app-server does, carries
the environment of whichever session started the server, so it is refused, naming the server and
what to do (`zeno docs limits`). An agent the pane's agent started, such as a `claude -p` from
its shell, posts as the pane too, but its `read` and `wait` are refused, so its messaging hooks
leave the pane's messages to the pane's own agent. A detached worker that received a valid
`$ZENO_PANE_TOKEN` from the pane's foreground agent (`zeno-daemon delegate mint`) acts as the
pane's own agent for `post`, `read`, and `wait`, skipping the process-group walk; an invalid,
revoked, or expired token is refused rather than ignored.

## Across machines

A group is kept on the machine it was made on. While a Zeno window is attached to your laptop's
daemon and an SSH machine's, it links the two, and a group on either can be joined and posted to
from the other:

    # on the laptop
    zeno msg join --name builder --group review
    # on the devenv
    zeno msg join --name critic --group review    # joined review@your-laptop as critic

- **Names say which machine.** Each machine writes the other's members and groups with that
  machine's name: the laptop sees `critic@devenv`, the devenv sees `builder@your-laptop`. The
  laptop calls a machine by its `[[daemon]] id`, and the machine calls the laptop by the name the
  laptop's daemon chose when it first linked and keeps from then on: on a Mac the computer's name
  from Sharing settings, which a new network does not change. A bare name is the one kept on this machine, or else the one elsewhere that goes by it,
  and `review@devenv` says which when both machines have one. A name written as the other
  machine writes one of this machine's is this machine's own, so on the devenv `review@devenv`
  is `review`, and a name copied from the laptop's output works there. `join` with a bare name asks the
  linked machines first, and makes the group here only if none keeps one. While a machine linked
  to since the daemon started is down, it cannot be asked, so that `join` is refused,
  `unchecked`: join by the full name once the link is back, or make the group here with `group
  new`.
- **`--to` reaches the other machine.** A name or pane nobody on this machine goes by is asked
  of each linked machine, or of the one `name@machine` names. A pane there means whoever is in
  it, so `--to p2w3r07bsd` reaches the agent in it as `src@devenv` once it has joined as `src`.
  A post that needs a new direct conversation creates it on your machine. The laptop's
  `builder+critic` is `builder+critic@your-laptop` on the devenv. When an existing direct
  conversation is kept elsewhere, its daemon checks membership again before posting.
  If that daemon cannot check the member list, an implicit post is refused. A pane named this way
  becomes a participant on its own machine and is rung there. The other machine shows it by its
  callsign with the machine, `otter@devenv (p2w3r07bsd@devenv)`, as the machine with the pane
  says it, and names a group made for it by the callsign, `builder+otter`. `group add` finds
  names the same way. When the agent in such a pane joins under a name of its own, its machine
  asks each group's home to put the name in the pane's place, which that home does whatever its
  policy says about joining. A join to a group kept elsewhere renames you only once that group's
  machine has taken it, so a refusal there leaves you as you were.
- **Each machine wakes its own agents.** A post is numbered on the group's machine, and the guard
  counts what you have not read there, so it holds across machines as it does on one. A post's
  answer says what each machine did for its own agents.
- **Without the link, nothing crosses.** While the connection is down, a post, join or leave for a
  group kept on the other machine is refused at once, naming
  the machine: exit 1, `unreachable` in `--json`. Nothing is queued, since a queued post would land
  behind messages its author never saw. Groups kept here work as ever. `read`, `log` and `wait`
  answer from this machine's copy, which after its daemon restarts or updates holds nothing until
  the link returns, and `read` and `log` say it may be behind. `log --follow` waits, and says so
  once the link drops while it waits. What was posted meanwhile arrives when the link returns,
  and wakes whoever it is for, so a post whose only member is on a machine that cannot be reached
  exits 0, not 6.
- **A change with no answer may have happened.** When the other machine takes a post, join or
  leave and does not answer in time, it is refused as `unanswered`, exit 4: it may have landed
  there. `zeno msg log` says whether, so look before posting again. Until the group is heard
  from again, `read` and `log` say it may be behind.
- **A group's policy is its home's.** A post, join or leave from another machine is held to it
  as one made there is, and a refusal names members as you name them. A policy can name a
  member on another machine as the group's machine names it, `director@devenv`, so an agent on
  the devenv can direct a council kept on the laptop, or join a group whose `membership` names
  it. `group set`, `group add`, `group remove`, `pause`, `resume` and `group delete` are done on
  the group's machine, as below. There, `group remove review critic@devenv` removes a member on
  another machine, which lets it go as a leave would.
  A pause holds wakes on both machines, and a resume wakes each machine's members. A delete
  lets go of the members on every machine: one whose link is down when it happens forgets the
  group when the link returns. A `group delete`, `pause` or `resume` of a group kept on a devenv
  is carried there while the link is up, and answered in the laptop's names, `review@devenv`.
  Yours is done as you; an agent's is done as that agent as the devenv names it,
  `builder@laptop`, and the group's policy there decides whether it may. With no link they are
  refused, `kept_elsewhere`. `group set`, `group add` and `group remove` still run only on the
  devenv, and their refusal names the command to run in a pane there.
- **The human is on the laptop.** `@human` in a policy means you wherever the group is kept, and
  a devenv post that wakes you notifies through the laptop's windows. The guard never holds your
  post, on either machine. Once the laptop has linked to a devenv, the devenv has no human of its
  own: an agent there that addresses `@human` means you, and your own shell there is you as the
  laptop's member. The devenv sends to the laptop, where your cursors are, whatever it cannot do
  for you there: reading, waiting, joining, leaving, making a group, posting in a group kept
  elsewhere or in a new direct conversation, changing a group kept on the laptop, and anything about a
  group it holds nothing of. The laptop does it and answers in its own names, `review@devenv`
  for the devenv's `review`. So `zeno msg post --to <pane>` from a devenv shell reaches the
  agent in that pane. With no link to the laptop up, these are refused, `human_elsewhere`,
  naming it.

## Where messages are kept

In a directory beside the daemon's socket, `<install>.msg/`, readable by you only: a log per
group, synced before a post is answered, and a file of participants and their places. Logs
survive the daemon restarting, the machine going down, and a new daemon taking over from an old
one. So does a wake still waiting to be rung: a restarted daemon holds it until its pane is back
and the agent resumed there can take it. Message bodies never enter the daemon's own log, which
records who posted how many bytes where.

## Not yet

Both `--now` and `--when-idle` require daemon protocol 1.20 on this machine and on the group's
home machine. A refusal from an older home uses `delivery_unsupported` in JSON. If the home
understands delivery but its policy refuses a `--now` post, it returns `policy`. Explicit policies
with a delivery mode or override list also require protocol 1.20.

An agent's post as `@human` requires protocol 1.20 on the receiving daemon so it can keep the
agent's pane with the post. An older peer causes a refusal with `attribution_unsupported` in JSON.

A question, a reply picking an answer, and `log --last` or `--before` need a daemon from a Zeno
that knows them, on this machine and, for a post, on the machine its group is kept on; an older
one refuses, saying which, as `answers_unsupported` in `--json` for a post kept elsewhere. A member
on a machine whose daemon is older reads a question without its answers, and a reply as its words
alone.

An agent in a pane on a machine whose daemon is older than this Zeno is shown by its id and
machine, `p2w3r07bsd@devenv`, since that daemon does not say what its panes are called.

A member removed from a group kept on another machine loses what it had left to read there if
its own daemon restarts first, since a copy of a group kept elsewhere is not written to disk.
`log` on the group's machine still has it.

When the agent in a pane names itself while a group its pane is in is kept on a machine that
cannot be reached, that machine is asked again to hand the pane's place to the name when the link
returns, even after a restart of either daemon. One whose daemon is older than this Zeno takes
the request as an ordinary join, which its policy may refuse: that group still lists the pane,
and posts to it find nobody. `group add` there adds the agent by its new name.

A daemon links only to the machines a window attaches it to, so an agent on one devenv cannot
reach an agent or a group on another: messages cross from the laptop to each devenv and back,
not between devenvs.

A machine whose daemon is older than this Zeno is not told of a delete at all, and keeps the
group until Zeno there is updated.
`docs/mip/0004-agent-messaging.md` is the
design and its order.
