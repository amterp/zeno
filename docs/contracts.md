# Zeno's contracts

Three things Zeno offers are written against by code Zeno does not ship: the Lua plugin API,
the API for programs (`proto/zeno_api.proto`), and `zeno events --json`. This document says
what each one holds and which names they share with each other, with the daemon protocol and with
`zeno window --json`.

It is a design. Section 9 lists every place where the tree differs from it, and the kan cards that
build it cite its sections. Where the tree and this document disagree, the tree is what runs and
this document is what it is being changed to. `docs/cli/plugins.md` and `docs/cli/api.md` stay the
reference for what a release does, and each change that builds part of this document updates them.
`docs/lua-plugins.md` is the design of the runtime underneath the Lua API: its crates, sandbox,
store and tests. Its sections on the API itself now point here.

Not covered: the file formats of a harness directory, a package manifest and `plugin.toml`, and
the CLI's grammar, except where they use a name from section 3. Section 10 lists what was noticed
about them on the way.

## 1. Who each contract is for

| Contract | Written against by | Where it is defined | Version |
|---|---|---|---|
| Lua plugin API | plugins: a person's `init.lua`, their `plugins/`, packages | section 5, and the reference `zeno docs plugins` generates (5.14) | its own, in `plugin.toml`'s `api` |
| API for programs | dashboards, a phone's server, notifiers, other tools | `proto/zeno_api.proto`, section 6 | its own, in `Hello` and `Welcome` |
| `zeno events --json` | scripts reading newline-delimited JSON | derived from the API's schema, section 7 | the API's |

Two more interfaces use the same names and promise nothing to outside code:

- **The daemon protocol** (`proto/zeno_daemon.proto`) serves Zeno's own app, bridges and CLI,
  and changes with them. It also carries what one daemon asks of another (6.5).
- **`zeno window --json`** is written for agents and scripts in a pane and is free to change
  between releases. A program that needs a promise uses the API.

One rule joins the first three: **a plugin, a program and a person at the CLI act on Zeno with
the same verbs**. `pane:compact{...}` in Lua, `pane.compact` in the API and `zeno pane compact`
are one verb with one set of fields, one set of guards, one way to make a repeat safe and one set
of words for how it ended (section 4). A plugin reads the same pane record a program reads
(section 3). So a fact has one name, and the built-in plugins act through nothing a person's own
plugin lacks, which `lua-agent-plugins` requires.

## 2. Versions

Both contracts stay 0.x. A version is a major and a minor, written `0.9`. A release that changes a
contract raises its minor once, however many changes it carries: the first change after a release
raises it, and the changes that follow before the next release share that minor. So a minor says
what a release shipped, and two builds of main between releases can share a minor and differ.

- **While a contract is 0.x, a minor may break what was written against the one before.** The
  release notes say when one does.
- A daemon names the oldest minor it still serves. A breaking change moves that up to the new
  minor.
- A program says its version in `Hello` and checks the daemon's in `Welcome`. A daemon serves any
  client of its major whose minor is at or above the oldest it serves, a client newer than
  itself included: that client reads `Features` (6.3) to learn what the daemon lacks. This is
  today's rule.
- A plugin says the lowest version it runs on, as `api = "0.3"` in `plugin.toml`. The daemon loads
  it when that version is between the oldest it serves and its own, and otherwise reports
  `needs_api` with both versions. `api` is a string, because a TOML number would read `0.10` as
  `0.1`, and a number is refused with a message naming the string to write. The person's own
  `init.lua` has no `plugin.toml`, declares nothing and runs against the daemon's version.
- The first release with a Lua API, 0.31.0, ships it as 0.2. The Lua API from before this document
  counts as 0.1, a label given afterward.

Each contract has a file that says what the last release shipped, and a test that fails when the
tree changes the contract without raising its version: `zeno_api.v0.baseline.proto` for the API,
which exists, and the reference table of 5.14 for the Lua API, which is new.

Each name below is in the contract from the minor of the release that first ships it. The schema's
comment on a field or request, and the Lua reference's `since` column, record that minor.

## 3. Names

### 3.1 Rules

1. **A thing's identifier has one field name, the kind of thing it is**: `pane`, `group`, `tab`,
   `daemon`. A pane's own record calls its id `pane`, and so does every other record that refers
   to a pane.
2. **A fact that can be absent is absent.** It is an `optional` field in a schema, `null` in JSON
   and `nil` in Lua. An empty string or a zero never stands for "none" or "unknown".
3. **A point in time is milliseconds since 1970 in a field ending `_at_ms` or `_since_ms`.** A
   length of time ends `_ms` after a word that is a length: `late_ms`, `give_up_after_ms`. No
   field holds seconds, and no time is a float.
4. **An episode is a record with a `number` and a `since_ms`.** An episode is one stretch of
   something being so for a pane: one turn, one dialog, one rest. `number` says which episode it
   is, and `since_ms` how long it has lasted:
   - Two reads show the same episode exactly when their numbers are equal. A pane never uses a
     number twice for one kind of episode, through a restart, a handoff and a reopening. Guards
     and operation names compare numbers, never dates, since two episodes can begin in one
     millisecond.
   - `since_ms` is when the episode began. When the daemon did not see it begin, because it met
     the agent already idle or restarted without the date, `since_ms` is when the daemon first saw
     it. So an episode is at least as old as `since_ms` says, and a delay counted from it is never
     too short.
5. **An enum's values are lowercase words in Lua and in JSON**, the schema's value without its
   prefix: `PANE_STATE_IDLE` is `idle`. Words with two parts use an underscore: `when_idle`,
   `follow_up`.
6. **A set of choices a person may pick from is `options`**, and the one picked is `answer`.
7. **An existing name is not changed only to add a unit.** `context_used` stays, documented as a
   percent. A name changes here when it misleads (`last_input_ms` reads as a length), when two
   interfaces name one fact differently, or when one name means two things.

### 3.2 A pane

The API's `Pane` message is the record. `zeno events --json` prints it by reflection (section
7), and a Lua pane is the same record converted the same way, with additions the reference marks
as Lua's own: `owned`, true when this daemon runs the pane, and the methods of section 5.

A pane on a linked machine is the record its own daemon published. While the link is down, the
daemon showing it says only what it can still stand behind:

- `state` is `unreachable`, `state_source` is `link`, `last_state` holds the state last heard,
  `state_since_ms` is when the link was lost, and the display fields follow that state.
- `in_reach` is false, `rest`, `block`, `wait`, `asks` and `unread_input` are absent and `pending` is empty,
  since each of them claims something about now.
- Everything else is as last heard.

When the link returns, the pane's own record replaces all of it, with the episode numbers its daemon
gave. A field an older daemon does not send is absent.

"Today" columns give the current name where it differs. An empty cell means the interface already
uses the name, and a dash means it lacks the fact.

| Fact | Name | Lua today | API today | Daemon protocol today | `window --json` today |
|---|---|---|---|---|---|
| id | `pane` | `id` | | | |
| callsign, absent when none | `callsign` | `""` when none | `""` when none | | |
| name a person or a session gave, absent when unnamed | `name` | `""` when none | `""` when none | `label` | `given_name`; `name` falls back to the callsign |
| the session named it | `name_from_session` | - | | `label_from_session` | - |
| terminal title | `title` | | | | - |
| working directory, nil in Lua and `""` in the API when none | `directory` | | | `cwd` | - |
| daemon that runs it | `source { daemon, instance }` | `machine`, which is the machine id for an owned pane and the link's name for any other | | - | `daemon` |
| harness, absent when none | `harness` | | `""` when none | `agent` | - |
| session, absent when none | `session` | | `""` when none | `session_id` | |
| where the session's transcript is | `session_transcript` | - | | | - |
| parent, absent when none | `parent` | | `""` when none | | |
| in a hidden tab | `hidden` | | | on the tab | listed under `hidden[]` |
| raises nothing for the person | `quiet` | | | | |
| what it holds | `content`: `shell`, `rows`, `web` or `conversation`, with the detail under `canvas` or `conversation` | - | the enum `content` and the oneof `body` | the oneof `kind` | `content` |
| its type | `type` and `type_source` | - | | the message `type` | |
| what its type calls it | `type_title` | | | | |
| state | `state` | | | computed, not a field | |
| what the state was read from | `state_source`: `hook`, `screen`, `process`, `osc7501`, `link` | | no `link`; unreachable is unspecified | no `link` | no `osc7501`; key removed when unreachable |
| when the state began | `state_since_ms` | `since_ms`, 0 for unknown | `since_ms` | | `since`, float seconds |
| state before the link was lost | `last_state` | - | | - | |
| whether a post would reach its agent now | `in_reach` | `parent_busy`, about the parent only | - | - | - |
| when input was last accepted into it | `last_input_at_ms` | `facts.last_input_ms` | `last_input_ms` | `last_input_ms` | `last_input_ms` |
| the agent's current turn | `turn { number, since_ms, by }` | `turn { serial, typed_by }` | - | - | - |
| the work somebody asked it for | `work { number, since_ms, reported }` | `work_since_ms`, `last_post_ms`, `asked_since_post` | - | - | - |
| at rest | `rest { number, since_ms }` | `rest_since_ms`, `facts.idle_since_ms` | `idle_since_ms` | `idle_since_ms` | `idle_since_ms` |
| a dialog blocks it | `block { number, since_ms }` | `block_since_ms` | - | - | - |
| it waits on something | `wait { number, since_ms, reason, source, ends_on, limit_ms, ran_out }` | `wait`, `facts.wait_*` | `facts.waiting` | `facts.waiting` | `facts.waiting` |
| input its program has not read | `unread_input { number, since_ms, bytes, program, pid }` | `unread { program, bytes }` | no `number` | no `number` | `since`, float seconds |
| its parent is closed | `orphan { number, since_ms, parent, parent_label, parent_closing, kept }` | `orphan { parent, since_ms, called }`, `since_ms` 0 for unknown | - | `parent_closed` | - |
| what the daemon has queued to type | `pending`: a list of `compaction`, `follow_up`, `line` | one word | - | `pending_compaction` | `compaction` |
| what its harness lets Zeno do | `can { compact, compact_focus, clear, type }` | `can`, with `read_prompt` always false | - | `agent_compacts`, `agent_clears` | `clearable` |
| whether its adapter reports | `adapter` | - | | | |
| how many contexts its agent has had | `context_generation` | `context` | `context` | `context` | - |
| the last replacement | `context_change { kind, at_ms }` | - | | | - |
| its agent is compacting its own context | `compacting_itself` | `facts.compacting`, for a harness that reports a fact of that name | - | - | - |
| what its agent reports | `facts` (3.3) | flattened | | | |
| how to draw it | `display_state`, `display_state_source`, `display_program_status_id`, `program_status[]` | - | | | |
| what plugins drew on it | `decorations[]` | - | | | |
| what plugins marked it with | `tags[]`, each a `plugin` and a `name` | - | | | |

Where each new or changed fact comes from. "Kept" says whether it survives a daemon restart and a
handoff, number included.

| Fact | Decided by the daemon that runs the pane, from | Present | Kept | Lua event |
|---|---|---|---|---|
| `state`, `state_since_ms` | detection, with `stuck`, `waiting`, `crashed` and `done` applied on top. `state_since_ms` dates the value published, where today it dates the detector's state before `waiting` and `done` | always | yes | `pane.state` |
| `in_reach` | true unless the agent is `working`, `blocked` or `stuck` and its harness's hook is not live (below) | when the pane has an agent | computed | `pane.state` |
| `turn` | what was typed into the pane and what detection saw, with or without a harness that reports its prompts | from an agent's first turn | yes | `pane.turn` |
| `work` | `turn` and the pane's conversations | from the first turn somebody asked for | through a live handoff, and across a daemon restart or reopen once reported | `pane.turn` |
| `rest` | `state` being `idle` or `done`, with no agent starting or being restarted in the pane. In a pane with no agent, its shell having been up past the startup grace with nothing in the foreground | while that holds | yes | `pane.state` |
| `block` | the terminal's dialog | while a dialog blocks the pane | yes | `pane.state` |
| `wait` | the agent's declared wait, or a screen rule | while it waits, and after a wait ran out until the next turn | yes | `pane.state` |
| `crash` | the exit status of the agent's command, reported by the pane's run script or its shell's integration, when it is nonzero, is not 130, and Zeno's restart did not end the agent | from the agent leaving until an agent starts in the pane or somebody types into it. `state` is `crashed` exactly while it has this | yes, with the session's resume, which no restart of the daemon runs | `pane.state` |
| `asks` | the question of the pane's type that a window has taken, the oldest of them: the type, the question's title and when a window took it. `state` stays the agent's own, and `display_state` is `blocked` | until it is answered or taken back | no | `pane.state` |
| `unread_input` | the pane's input queue | while its program reads nothing. A pane with an agent is `stuck` exactly while it has this; a pane with no agent can have it and is never `stuck` | no | `pane.unread_input` |
| `orphan` | learning that the parent closed, from its own record, the parent's daemon, or the app | until the pane closes or its parent is reopened | yes | `pane.parent` |
| `compacting_itself` | the harness's report that its agent began compacting, or an agent-reported fact named `compacting` | from that report until the context generation next changes | no | `pane.session` |
| `pending` | the compaction slot and the queue of lines waiting for a ready prompt | always, empty for none | no: what was queued is gone | `pane.changed` |
| `can` | the harness's manifest | when the pane has a harness | computed | `pane.harness` |
| `reopened_after` | the daemon's closing counter when the pane was reopened | when the pane was reopened, absent if never reopened; changes on each reopen | yes | `pane.changed` |

Notes on single rows:

- **`type` and `content`.** `kind` had to mean either the name of a pane's type or what the pane
  holds, so each got a field. The schema keeps one oneof for the detail, as `pane-body` decided,
  named `body`. Reflection prints a oneof as a key with the oneof's name whose value is the arm set,
  beside the arm itself: `"body": "canvas", "canvas": {...}`. A pane that holds something this
  reader does not know has the content `unspecified` and prints `"body": null`, and a reader treats
  it as unknown, never as a terminal. In Lua, reading `kind` of a pane is an error that names the two
  fields. `ConversationTarget.daemon_id` becomes `daemon`.
- **`state_source`.** `link` joins the API's enum. The app's own enum gains `osc7501` and `link`
  so `window --json` can print both.
- **`state` and OSC 7501.** What a program's status report changes is
  `osc-7501-and-7577-adoption`'s to say, and this document changes none of it. Where a report
  only draws, it is in `display_state`, and no episode follows it.
- **`last_input_at_ms`** is when input was last accepted into the pane, typed by a person or by a
  program, a wake included. A change to it alone publishes nothing: no API event, no Lua event. A
  reader gets its current value with the pane's next change or a snapshot. Today it publishes a
  pane event of its own about once a second while somebody types.
- **`turn`.** `number` rises with each turn. `by` says what started it: `typed` (a person, or
  `zeno pane send`), `message` (the daemon typed for somebody's work: a wake for a post, or a
  line typed with the type verb), `chore` (the daemon's own upkeep, a line typed with
  `turn_by = "chore"`, or the agent compacting by itself) or `unknown`. The daemon can correct
  `by` after the turn began, without `number` rising, when a later report says the agent was
  compacting by itself. `pane.turn` fires for the correction too.
- **`work`** is the stretch of work somebody asked this agent for. A stretch begins with the
  agent's first turn unless a chore began it, with a turn that somebody typed, or with a turn that
  follows a post asking the agent something since it last posted: a post that is not marked
  `no_reply`, is not Zeno's own and is not the agent's. A turn begun by a chore, the first one
  included, or by a later wake for nothing new belongs to the stretch before it, if there is one.
  A later turn nobody prompted begins no stretch, even when none has begun yet.
  A post begins at most one stretch: the daemon marks it, by its group and entry number, when a
  turn it woke the pane for begins a stretch, and a later wake or ring for that same post belongs
  to the stretch it began. A line typed with the type verb is not somebody typing: with
  `turn_by = "message"` its turn begins a stretch only when one of the posts it wakes the pane for
  does. A turn first seen at a dialog counts from when the dialog appeared.
  `reported` is true once the agent has posted since the stretch began. The pane's daemon decides
  both from what it did itself, in the order it did it: the posts it woke the pane for and the posts
  it took from the pane, wherever their groups are kept. A correction to `turn.by` corrects `work`
  with it. After a daemon restart or pane reopen, a restored pane starts a new stretch only when
  somebody types or a new post starts a turn. Startup can redraw the prior session's output.
- **`rest`** keeps its number for as long as the pane stays at rest, through `idle` and `done`,
  so two reads with the same number mean the agent did nothing between them.
- **`block`.** A new number is given each time the pane becomes blocked, and each time one dialog
  replaces another where the harness's detection tells them apart. Where it cannot, two dialogs
  back to back are one episode.
- **`wait`.** `reason` is what the agent said it waits on. `source` is `declared` when the agent
  declared the wait and `screen` when a screen rule read it. `ends_on` is what ends a declared wait
  besides its limit: `message`, `exit`, or absent when only its limit or the agent's next report
  does. A declared wait that is declared again is a new episode. `limit_ms` is the limit the wait
  was declared with, when it has one. `deadline_ms` is when a wait declared with `--until-time`
  ends, in milliseconds since the epoch; such a wait has no `limit_ms`, and Zeno tells the agent
  when it ends this way. A wait that reaches its limit with nothing ending it stays,
  with `ran_out` true, until the agent's next turn. `facts.waiting` leaves `facts`: the reason is
  `wait.reason`.
- **`orphan`** is present while the pane's parent is closed. `parent` keeps the closed parent's id,
  `since_ms` is when it closed, and `parent_closing` says which closing of that parent this is, a
  number the parent never reuses, so every helper orphaned by one closing carries the same one.
  Reopening the parent ends the episode, and a later closing begins another. The parent's daemon
  gives the closing its number. If a window reports a closing whose number it no longer has,
  `parent_closing` is zero. The numbered orphan episode still begins. A linked parent can reclaim the
  helper once its reopen number advances past the one already in the mirror when the report arrived.
  Any linked parent reclaims a helper only if its daemon, asked then, has it open: the reopening the
  mirror shows can be older than the parent's last close.
  A helper's daemon that learns of the reopening late, after a lost link returns,
  ends the episode then and reopens a helper it closed `with_parent` under that closing, as a
  reopening on one daemon does today. An orphan closes once at rest unless a person took it over,
  which sets `kept` and publishes the change, where today it publishes nothing.
- **`in_reach`** is today's rule for whether a parent can hear its helper, said for every pane: an
  agent at work hears a post only while its harness's hook is live, which means the hook last read
  messages for it within the message service's live interval, five minutes today. A post between
  two tool calls is heard. `in_reach` changes with `state`, with a hook's first read, and when the
  interval runs out with no new read, and `pane.state` fires for each.
- **`compacting_itself`** is true from when the pane's harness reports that its agent began
  compacting its own context, as Claude Code's hook does, or the agent reports a fact named
  `compacting`. It clears at the first of three things: the context generation changes, the harness
  reports that the compaction ended, or the pane next comes to rest in the same generation, which
  covers a compaction that was abandoned and a report that never came. `pane.session` fires when
  it is set and when it clears.
- **`can.type`** says the harness's prompt can be read, so a line can wait for it. Whether the
  prompt is ready now is checked when the line is typed.
- **`context_generation`** rises whenever the pane's agent begins with a context it did not have:
  a compaction, a clear, a new session, an agent arriving or leaving, a restart and a reopening.
- **Gone from Lua:** `id`, `machine`, `since_ms`, `activity`, `work_since_ms`, `rest_since_ms`,
  `block_since_ms`, `unread`, `parent_busy`, `helpers`, `last_post_ms`, `asked_since_post`, `rev`,
  and the facts `lifecycle_revision`, `wait_noticed`, `wait_ran_out`, `wait_limit_ms`,
  `idle_since_ms`, `compacting` and `parent_told`. Each is a field of the table under another name,
  or a number the daemon computed for one built-in plugin that the episodes above now state for
  every pane.
  `activity` was `state` without `done`: a plugin that means "at rest" reads `rest`.

### 3.3 Facts

`Pane.facts` is what the pane's agent reports, under the names the API has today: `context_used`
(percent of the model's whole context window, 0 to 100), `context_tokens`, `context_window_tokens`,
`subagents`, `model`, `effort`, `cost_usd` and `other`, a map from a name to a string for anything
else a harness sends.

Lua reads the same shape. An agent-reported key is `pane.facts.other.<key>` and can no longer
overwrite `model` or any other named fact, as it can today.

### 3.4 Groups and posts

| Fact | Name | Lua today | API today | Daemon protocol today |
|---|---|---|---|---|
| the group | `group` | `id` and `name`, both | `Group.name` | `name` |
| where it is kept | `home { daemon, machine }` | a string | | - |
| its members, as participant names | `members` | records `{ name, pane, kind }` | | |
| whether deliveries are paused | `paused`, on the group | - | | inside `Policy` |
| how its posts are delivered | `policy.delivery`: `now` or `when_idle` | - | `Policy.when_idle` | `Policy.when_idle` |
| who may post against that | `policy.may_override`, absent for anyone | - | `Policy.urgent`, where empty is ambiguous | `Policy.urgent` |
| the rest of its policy | `policy.ring`, `policy.allow`, `policy.membership` | - | | |
| a log entry's number and time | `number`, `at_ms`, on the entry | `seq` | | `seq` |
| a post's author | `author` | `from` | | |
| whom it is for | `to` | | | |
| the delivery a new post asks for | `delivery`, absent for the group's | `"now"`, `"when-idle"` | `urgent`, `when_idle` | `urgent`, `when_idle` |
| the delivery a kept post was given | `delivery` | - | - | - |
| whether that went against its group | `override` | `urgent` | `urgent` | `urgent` |
| choices offered with it | `options` | - | `answers` | `answers` |
| the choice its author recommends | `recommended` | - | | |
| the post it answers, and with what | `answering { question, answer }` | - | | |
| needs no reply | `no_reply` | - | | |
| the program or plugin it came through | `via`, `via_plugin` | - | | |
| the agent's pane that posted it as the human | `via_pane` | - | `Post.via_pane` | `Message.via_pane` |
| where a member has read to | `place` | `through` | | |

The API's shapes stay as they are: a group's log is a list of `Entry`, each with `number`,
`at_ms` and one of `post`, `made`, `joined`, `left` or `changed`. Lua reads an entry in that
shape, so a post's text is `entry.post.body`.

A kept post's `delivery` is the mode the group's home gave it when it kept the post, and
`override` is true when that differed from the group's policy at that moment. Both are decided
once, so a later change of policy does not relabel old posts, as the API's `urgent` is relabeled
today. A post kept before its home recorded the two has neither: no log says what the policy was
when it was kept. Neither says when a recipient got the post: a paused group holds a `now` post,
and each recipient's outcome is in the answer to the post, as today. `urgent` and `when_idle`
leave every interface.

A participant is named as `zeno msg` names one: `@human` for the person, a pane's id for a pane
on this machine, and `name@machine` for one kept elsewhere. `zeno.pane(name)` answers the pane
behind a participant name when this daemon can see it.

A post's `author` is who it speaks for. A plugin's post is written by `@zeno`, as today, and
names the plugin in `via_plugin`. A program's post is written by the participant it posts as and
names the program in `via`. A post an agent's pane made as `@human` names that pane's
participant in `via_pane`; it is absent on every post that did not come through an agent's pane.
A post an HTML canvas's page made through `window.zeno` is written by the canvas's participant
and has `author_kind` `canvas`. The canvas is a member of no group, and a post addressed to one
is refused.

### 3.5 What a member holds unread

A plugin reads holdings with `zeno.holding(filter)` (5.3). Each is one member's unread posts in
one group, with what the member's daemon knows about delivering them:

| Field | Meaning |
|---|---|
| `group`, `member` | whose, where |
| `pane` | the member's pane, absent for a member that is not a pane this daemon can see |
| `first`, `first_at_ms` | the number of its first unread post, and when that was posted |
| `authors` | who wrote what it holds |
| `wake` | `none`, `pending`, `rung`, `unsent` or `held` |
| `woken` | true when the member was already rung for what it holds, so a ring now is refused |
| `held_kind`, `held_reason` | why the wake is held, as a word and as a sentence, when `wake` is `held` |
| `prompt` | how the member's prompt reads: `empty`, `covered` or `unreadable` |
| `prompt_diagnosis { rule, shape, title_shape }` | which rule could not read the prompt, when one could not |
| `agent_starting` | true while the pane's agent has not started yet |
| `can_ring` | whether the member's doorbell can ring now |
| `parents` | the member's parents who will be told about it, empty for none |
| `closed { by, at_ms, callsign }` | present when the member's pane closed: who closed it, as a list; when, by the clock of the daemon reading it, even for a pane on a linked machine; and the callsign it had, when known |
| `grid { cols, rows }`, `zoomed_on` | the size of the member's pane and the pane zoomed over it, for saying why a prompt is covered |
| `revision` | an opaque string that changes whenever anything above does, and is never the same after the member's daemon restarts or a link to it is made again |
| `drawn_ms_ago` | milliseconds since the member's pane last drew, when known; absent for a pane on a linked machine, and does not change `revision` |
| `stale` | true when the member's machine cannot be reached, so the rest is as last heard |

These are today's fields with three changes. `pane_facts` is gone: `activity`, `state_since_ms`
and `unread_input` are on the pane (`zeno.pane(holding.pane)`), which for a linked machine is
now the whole record, and the rest moved up into the holding. `parent_will_hear` is `parents` not
being empty. `member_callsign` and `epoch` are gone: the first is the pane's `callsign`, and
`revision` now says what `epoch` said.

A program reads what waits on the person from `TOPIC_ATTENTION` and where members have read
from `TOPIC_PLACES`. A daemon peer also receives the number and attribution of the first unread
post each plugin addressed to each pane on the sender. `zeno.holding` uses those facts for the
plugin that made the post.

### 3.6 What a plugin publishes

| Fact | Name | Today |
|---|---|---|
| the daemon whose plugin published | `source` | on a record; missing from a removal and from an event's own message |
| the plugin, a namespace, a key | `plugin`, `namespace`, `key` | |
| the pane it is about, absent for none | `pane` | not on an event |
| the value | `value` | `json`, a string holding JSON |
| when | `set_at_ms` on a record, `at_ms` on an event and on a removal | a removal has none |
| kept across a restart | `durable` | Lua option `persist`; not said in the API |
| an event's name | `name` | |

All three messages, `PluginRecord`, `PluginRecordRemoved` and `PluginEvent`, carry `source`,
`plugin`, `namespace`, `pane` and a time.

`value` is a message of the API's own, since the schema imports nothing: one of `null`, `bool`,
`integer` (a signed 64-bit integer), `number` (a double), `string`, `list` or `object`. It keeps
an integer apart from a float, which a JSON value with one number type cannot, so `zeno events
--json` prints real JSON and no reader parses a string. An integer prints with every digit. A
reader that parses JSON numbers as doubles loses the low digits of one past 2^53.

## 4. Verbs

### 4.1 The verbs

| Verb | Lua | API | CLI | What `done` means |
|---|---|---|---|---|
| compact | `pane:compact{...}` | `pane.compact` | `zeno pane compact` | the harness's compact line was typed and taken, and the `then_prompt` after it |
| clear | `pane:clear{...}` | `pane.clear` | `zeno pane clear` | the same for its clear line |
| type | `pane:type_line(text, {...})` | `pane.type` | `zeno pane send --when-ready` | the line was typed at a ready prompt and taken |
| send | `zeno.pane.send(pane, {...})` | `pane.send` | `zeno pane send` | the input was handed to the pane's terminal, or with `confirm` the pane shows it |
| call | `zeno.pane.call(pane, method, args, {...})` | `pane.call` | `zeno pane call` | the method of the pane's type ended, and the ending has its `result` |
| close | `pane:close{...}` | `pane.close` | `zeno pane close` | the pane closed, or the daemon queued `after_turn` |
| post | `zeno.post{...}` | `msg.post` | `zeno msg post` | the post is kept at its group's home |
| ring | `zeno.ring{...}` | `msg.ring` | `zeno msg ring` | the wake was handed to the member's doorbell. The holding's `wake` says what became of it |
| msg.group_new | `zeno.msg.group_new(group, {...})` | `msg.group_new` | `zeno msg group new` | the group was made with its members |
| msg.group_set | `zeno.msg.group_set(group, {...})` | `msg.group_set` | `zeno msg group set` | the policy fields given were set, and the others kept |
| msg.group_add, msg.group_remove | `zeno.msg.group_add(group, members, {...})` and the like | the same names | `zeno msg group add`, `remove` | every member named was added or removed. `already` when all were there to begin with |
| msg.group_delete | `zeno.msg.group_delete(group, {...})` | `msg.group_delete` | `zeno msg group delete` | the group and its log are gone |
| msg.pause, msg.resume | `zeno.msg.pause(group, {...})`, `zeno.msg.resume(group, {...})` | the same names | `zeno msg pause`, `resume` | the group is paused or resumed. `already` when it was |
| msg.open | `zeno.msg.open(group, {...})` | `workspace.change` with `msg_open` | `zeno msg open` | the group's conversation is in a pane, with the keyboard there unless it was asked for `hidden` or `minimized`. Ends with `pane` and `callsign` |
| msg.close | `zeno.msg.close(group or pane, {...})` | `workspace.change` with `msg_close` | `zeno msg close` | the conversation's pane closed. The person is still in the group |
| forward.add | `zeno.forward.add{...}` | `forward.add` | `zeno forward add` | the forward listens. Ends with `id` and `listen`, and `already` when one was asked for with the same two ends |
| forward.remove | `zeno.forward.remove(forward, {...})` | `forward.remove` | `zeno forward remove` | the forward is gone |
| forward.open | `zeno.forward.open(pane, {...})` | `forward.open` | `zeno forward open` | the pane's port is reachable from this machine at `url`. No browser was opened. Ends with `id` and `listen` too when the port needed a forward |
| new | `zeno.pane.new{...}` | `pane.new` | `zeno pane new` | the pane was made and its command started |
| rename | `zeno.pane.rename(pane, name, {...})` | `pane.rename` | `zeno pane rename` | the pane has that name, or none |
| color | `zeno.pane.color(pane, color, {...})` | `pane.color` | `zeno pane color` | the pane has that color, or none |
| quiet | `zeno.pane.quiet(pane, quiet, {...})` | `pane.set_quiet` | `zeno pane quiet` | the pane is quiet, or no longer is |
| mark_unread | `zeno.pane.mark_unread(pane, {...})` | `pane.set_seen` | `zeno pane unread` | the idle agent's finish reads unseen |
| mark_seen | `zeno.pane.mark_seen(pane, {...})` | `pane.set_seen` | `zeno pane seen` | the pane's finish reads seen |
| hide | `zeno.pane.hide(pane, {...})` | `pane.set_hidden` | `zeno pane hide` | the pane is in a hidden tab of its own |
| show | `zeno.pane.show(pane, {...})` | `pane.set_hidden` | `zeno pane show` | the tab that holds the pane is shown |
| restart | `zeno.pane.restart(pane, {...})` | `pane.restart` | `zeno pane restart` | the agent was ended and the line that resumes its session typed |
| restart_type | `zeno.pane.restart_type(pane, {...})` | `pane.restart_type` | `zeno pane restart-type` | what the pane's type runs was started again |
| reopen | `zeno.pane.reopen(pane, {...})` | `pane.reopen` | `zeno pane reopen` | the closed pane is back, and has the keyboard when `focus` asked for that |
| adopt | `zeno.pane.adopt(target, parent, {...})` | `pane.adopt` | `zeno pane adopt` | each helper's parent is the pane named |
| canvas_open | `zeno.canvas.open{...}` | `pane.new_canvas` | `zeno canvas open` | the canvas pane was made, with its document on disk |
| canvas_write | `zeno.canvas.write(pane, {...})` | `pane.write_canvas` | `zeno canvas write` | the document was replaced on disk |
| cancel | `pane:cancel(operation)`, `zeno.cancel(operation)` | `api.cancel` | `zeno pane cancel` | see 4.4 |

For a program, `new`, `reopen`, `restart`, `canvas_open` and `canvas_write` are the requests they were before
a plugin could call them (6.1): each keeps a request id of its own and takes no guards. The CLI's
commands for the verbs after `ring` take no `operation` and no guards either. Each is answered at
once, and setting a pane's name, color or mark twice does no harm.

These are all the ways a plugin acts on a pane or a conversation. The API has more requests, which
section 6 lists.

`type` and `send` both type into a pane. `type` is for giving an agent a line: it waits until the
agent is idle at an empty prompt, and refuses a pane with no agent. `send` types at once into any
terminal pane, so it reaches a plain shell, a dialog or a menu, and takes keys as well as text. It
refuses text `not_ready` while an agent's prompt holds a draft, unless `append` is set. A send that
was typed and could not be confirmed ends `unknown` with `interrupted`, never `refused`: a refused
operation may be tried again, which would type the text twice. Once a send is handed to the
terminal a cancel cannot take it back, even while the program there is not reading. Like the text of
every other verb, what it types is written to the daemon's private journal of intents, where it can
stay for a while after the send ends. For a program, `pane.send` is the
request it was before a plugin could call it, as for `new` above.

What replaces today's nine intents:

| Today | Becomes |
|---|---|
| `type_when_ready` | `type` |
| `close_orphan` | `close`, with `with_parent` and `expect` |
| `tell_maker` | `post` to the pane's `parent`, with `between` |
| `tell_person` | `zeno.post{ to = "@human", track_reply = true, ... }` (5.9) |
| `wake_again` | `ring` |
| `cancel` as an intent | `cancel`, which is not an intent and reports nothing of its own |

### 4.2 Fields

Every verb takes `operation`, `expect`, `unless`, `give_up_after` and, in Lua, `retry_after` and
`data`. 4.3 to 4.5 define them. In Lua, `new` and `canvas_open` must name their `operation`: an
unnamed call is a new use each time, and would make a second pane after a reload. The rest:

| Verb | Field | Meaning |
|---|---|---|
| compact | `focus` | what to keep, for a harness whose compact line takes it (`can.compact_focus`) |
| compact, clear | `then_prompt` | a prompt typed once the new context is ready |
| type | `text` | the line |
| type | `turn_by` | what the turn this line starts is attributed to (3.2): `message`, the default, or `chore`, a line nobody waits on an answer to |
| send | `text`, `keys`, `enter` | what to type, in that order: text, keys named as a keybinding is (`esc`, `ctrl+c`), then Return |
| send | `append` | adds the text to a draft the agent's prompt holds |
| send | `confirm` | reads the pane back, and ends `done` only once the text shows or, for keys alone, the pane changes |
| send | `force` | sends a line longer than the pane's terminal takes, which is otherwise refused `invalid` |
| close | `with_parent` | the pane closes as part of its parent's closing, so reopening the parent reopens it. Refused `busy` unless the pane is an orphan nobody took over, at rest, with no agent starting or being restarted in it. The daemon checks that under the lock it closes with, whatever `expect` says |
| post | `to` | a participant name or the id of a pane this daemon can see, or a list of them |
| post | `group` | the group to post in |
| post | `between` | participants whose conversation to post in, when no `group` is given |
| post | `body` | the text |
| post | `delivery` | `now` or `when_idle`. Absent takes the group's |
| post | `options`, `recommended` | choices to offer, and the one the author recommends |
| post | `answering` | the question this post answers, and the answer (API and CLI only; Lua's `zeno.post` rejects it) |
| post | `no_reply` | the post needs no answer |
| post | `track_reply` | in Lua, deliver the person's answer as `msg.answered` (5.9) |
| post | `about` | the pane `expect` and `unless` are checked against, and the pane a banner leads to |
| post | `as` | in the API only: the participant a program posts as |
| ring | `group`, `member` | whose wake to repeat |
| new | `run` | a shell line for the pane's shell to run as it starts. In Lua, `command` is a list of words that are quoted into one, and a call gives `run` or `command` |
| new | `directory`, `env`, `name` | the absolute path it starts in, variables set for it, and its name |
| new | `helper_of` | the pane it is a helper of. It is made hidden in the tab that pane's helpers share, and quiet unless `quiet` says otherwise. `expect` and `unless` are checked against this pane |
| adopt | `target`, `parent` | the helper to hand over, or `{ helpers_of = pane }` in Lua and `helpers_of` in the API for every helper of a pane but `parent`, and the pane to be its parent |
| new | `hidden`, `quiet` | makes it in a hidden tab of its own, or quiet |
| new | `machine` | the daemon to make it on, as a pane's `source.daemon` names it. Absent is the daemon that was asked |
| rename | `name` | the name. Absent takes the name away |
| color | `color` | a terminal hue or `#rrggbb`. Absent takes the color away |
| quiet | `quiet` | true or false |
| restart | `env` | variables set for the agent it starts again |
| canvas_open, canvas_write | `kind`, `body`, `title` | the document: `markdown`, `html`, `image` or `url`, its text or an image's bytes, and the title in the pane's header |
| canvas_open, canvas_write | `image_type`, `url` | an image's media type, and the address a `url` canvas shows in place of a `body` |
| canvas_open | `name` | the pane's name |
| canvas_open | `beside`, `side`, `ratio` | the pane it splits, the side it goes on (`right` when not said), and the share of the split that pane keeps. Absent `beside` is a tab of its own. `expect` and `unless` are checked against `beside` |

A post with no `group` goes to a conversation among some participants: those in `between` when it is
given, otherwise the author and everyone in `to` when the author is a participant, as today. The
conversation is chosen as `tell_maker` chooses it today: the group that holds exactly those
participants if there is one, otherwise the only group they all share, wherever it is kept, and
otherwise a new group of exactly them, which Zeno names. A plugin's post has `@zeno` for an
author, which is no participant, so with neither `group` nor `between` it must name one recipient
and goes to that recipient's own conversation with Zeno.

`cancels`, `expect_session`, `expect_context`, `expect_no_session`, `unless_pending`,
`unless_busy`, `unless_holding`, `expect_holding`, `expect_first`, `expect_rest_since_ms`,
`expect_lifecycle_revision`, `delivery_key`, `key`, `block`, `orphaned_at_ms` and `alone` are gone.
Each is one of the fields above, or a guard of 4.3. `then_prompt` keeps its name: `then` is a
reserved word in Lua.

In the API, a duration is a `_ms` field (`give_up_after_ms`). In Lua it is a string with a unit
(`"10m"`), and any Lua field ending `_after` has a twin ending `_at_ms` that takes a point in time
(`give_up_at_ms`), so a plugin holding a deadline does not turn it back into a length.

### 4.3 Guards

A guard says what must still be true for the verb to go ahead. There are two kinds.

**`expect`** names fields of one pane and the values the caller saw. The verb is refused unless
each named field still has that value:

| Field | Compared |
|---|---|
| `session`, `harness`, `parent`, `state`, `compacting_itself` | the value |
| `context_generation` | the number |
| `turn`, `work`, `rest`, `block`, `wait`, `unread_input`, `orphan` | the episode's `number` (3.1) when a number is given, or every field of a table given for it |
| `holding` | a holding the caller read (3.5): the member still holds the same first unread post at the same `revision`, and the copy checked is `stale` exactly when the caller's was |

`false` expects the field to be absent. A Lua table cannot hold `nil`, so `{ session = pane.session
}` would drop the guard for a pane with no session. `pane:expect(...)` builds the table from the
record: `false` for what is absent, and for an episode a table of its `number` and its other fields,
without `since_ms` and `unread_input.bytes`. A guard built this way fails when anything the caller
read about the episode has changed, such as a wait that ran out or work that was reported:

    pane:compact{ expect = pane:expect("session", "context_generation") }
    pane:close{ expect = pane:expect("orphan", "rest") }

On a post, `holding = false` expects the `about` pane to hold nothing unread.

**`unless`** is a list of conditions that refuse the verb:

| Word | Refuses when |
|---|---|
| `pending` | something is already queued for the pane (`Pane.pending` is not empty) |
| `out_of_reach` | someone the post is `to` is out of reach: a pane whose `in_reach` is false or that cannot be read, a pane at work when the post's delivery, its own or its group's, is `when_idle`, or the person when no window can show them a banner |
| `holding` | the pane holds an unread post |

Which guards a verb takes, what they read, and who checks them:

| Verb | `expect` reads | `unless` takes | Checked by |
|---|---|---|---|
| compact, clear, type | the verb's pane | `pending`, `holding` | the daemon that runs the pane: `expect` and `unless = pending` under the lock it queues and types with, `unless = holding` before that lock |
| send | the verb's pane | `pending`, `holding` | the daemon that runs the pane, as it takes the verb up, and `expect` again just before it hands the input to the pane's terminal |
| close | the verb's pane | `holding` | the daemon that runs the pane: `expect` under the lock it closes with, `unless = holding` before that lock |
| rename, color, quiet, mark_unread, mark_seen, hide, show, restart, canvas_write, call | the verb's pane | `holding` | the daemon that runs the pane, as it takes the verb up |
| adopt | the one helper | `holding` | the daemon that runs the helper, when the daemon that acts asks it, before anything changes. With `helpers_of`, a guard is an error |
| new, canvas_open | the `helper_of` pane, or the `beside` pane | `holding` | the daemon that makes the pane, as it takes the verb up. With no such pane, a guard on a pane is an error |
| post | the `about` pane, and `holding` | `pending` and `holding` about the `about` pane, `out_of_reach` | each fact by the daemon that owns it, as below |
| ring | `holding` only | none | the member's daemon, as it hands the wake over |

A guard a verb does not take is an error. In the API, `expect.holding` does not exist: a program
has no way to read a holding, so that guard is Lua's, and `msg.ring` from a program takes none.

When a guard is checked:

- `expect` is checked when the daemon takes the verb up and again before each write to the pane, a
  Return pressed again for a line left in the prompt included. For a queued compaction that can be
  minutes later. A `send` is handed to the pane's terminal whole, and is not checked again between
  its keys.
- `unless` is checked only when the verb is taken up. What the verb itself then queues never counts
  against it.
- A `then_prompt` is not checked against `expect`: the compaction it follows has changed the session
  and the generation by then. The daemon takes the first change of context it sees after it typed
  the line, or while it was typing it, to be the line's own, as it does today. No harness says which
  line a new context came from, so a person who clears the context by hand at that moment gets the
  prompt. From then on the prompt is typed only while `context_generation` stays at that value.
  Otherwise the verb ends at step `then`: `refused` when none of the prompt was typed, and
  `unknown` when its text is already in the prompt (4.5).

For compact, clear, type, close and ring, one daemon owns every fact the guards read and checks
them under the lock it acts with, so the check is exact - with one exception: compact, clear,
type and close check `unless = holding` against the message store before taking the session lock,
so a post that arrives between the check and the action can slip through. A post can depend on
three daemons: the
one that runs the `about` pane, the one that runs a recipient, and the group's home, which appends
the post. For a post:

- `holding` is checked by the home of the group the holding is in, against its copy. When the post
  is appended at that same home, the check is made as it appends, and is exact for what the home
  knows. When the post goes to another group's home, as a banner about a stalled group does, the
  holding's home checks before the post is sent on, like the guards below. A daemon asked to check
  a holding it has no copy of refuses with the guard `holding`. So does one asked for a post that
  expects a holding in a group kept on another machine, unless the post is to the person about a
  pane of its own, whose holdings it knows first hand. A caller that read a `stale`
  holding, to say that a member's machine cannot be reached, passes only while the checked copy is
  still stale. A ring never passes on a stale one.
- `out_of_reach` is checked once by the daemon that takes the post up, before it sends the post to
  the home:
  - For an agent on another machine, it asks that machine as it checks. An agent it cannot ask
    about is out of reach: one whose machine is not linked, or one on a third machine, neither this
    one nor the group's home, when the group is kept elsewhere.
  - An agent on another machine is out of reach when the participants named by `between` share no
    conversation yet. A post to one of a pair `about` the other, such as a helper's first notice to
    its parent, checks the recipient's pane state on its own daemon before creating a conversation.
  - For a person homed on another machine, it reads what that machine's daemon last said of its
    windows, or, of a daemon older than 1.20, only that the link is up.
- Every other guard is checked once, by the daemon that owns the fact, after the post is taken up
  and before it is sent to the home. The post goes ahead only if each passed.
- A post that no daemon has taken up has had no guard checked. One to the person alone is taken up
  at their home, so with the link to it down it ends `gave_up` with `unreachable` (4.4, rule 6),
  whatever its guards.
- A fact checked that way can change between its check and the append. So a guard on a post
  narrows a race and does not close it, on one machine or three. A plugin uses one to avoid
  saying something stale, and must not rely on it where a stale post would do harm.

A guard that fails ends the verb `refused` with the reason `guard`, and `guard` names the field or
word that failed: `context_generation`, `pending`. The one exception is a guard that fails before
a Return is pressed again for a line already left in the prompt: the line may yet be taken, so the
verb ends `unknown` (4.5). A verb for a daemon too old to check a guard is refused before it is
sent (4.6), so no guard is dropped on the way.

Without `unless = { "pending" }`, what is already queued decides:

- A pane holds at most one queued compaction or clear, and at most one queued line.
- A compaction or clear asked by a person or a program replaces whatever compaction or clear is
  queued, a plugin's or their own, as today. What it replaced ends `superseded`, at step `then` when
  its first line was already taken.
- A plugin's compaction or clear never replaces one: it is refused `pending`. So is any second line.
- Whether a request names an `operation` changes none of this.

### 4.4 Operations

`operation` is the caller's name for one piece of work, and it is what makes a repeat safe. It
replaces Lua's `op`, the submission id, `delivery_key` and `tell_person`'s `key`.

**An operation's name belongs to its caller, and to nothing else.** The caller is a program's
`Hello` name together with the daemon it asked, or a plugin: its name, where it came from (5.1) and
the daemon it runs on. A program that asks two daemons is two callers. Two panes
are two operations only when the name says so, so a plugin that means "once for each pane" puts
the pane in the name:

    "threshold:" .. pane.pane .. ":" .. pane.context_generation

A name used again for other work is refused `operation_reused`. Other work means another verb,
another pane for a pane verb, another `group`, `between` or `to` for a post, or another `group` or
`member` for a ring. No other field is compared: a repeat with a new `body` or new guards is the
same work.

The rest of this section, with 4.5 and 4.6, is written from a model that a checker runs:
`docs/models/verbs.qnt`. The model has a caller that calls, repeats, cancels and forgets, the two
daemons below, a link between them that drops, delays and repeats messages, a restart of either
daemon, and records that expire. It follows which try may act, which ending each try gets, and
what a restart, a lost message or a forgotten record does to either, and the checker holds it to
the six properties at the end of this section. It does not hold a verb's fields, its target or its
deadline as values, and it has no answer of `queued` or `started` and no `already` mark, so what
this section says about those is prose alone. `docs/models/README.md` lists what the model leaves
out.

**A use and its tries.** A *use* of a name begins with the first call under it. It ends when the
caller forgets the name (5.4) or its time runs out (below). A *try* is one attempt within a use. A
use's tries are numbered from 1, and the next begins only when the caller calls again after the
last one ended in a way that allows another (4.5). At most one try of a use ever acts.

A call can be refused before any try begins: `invalid`, `operation_reused`, `peer_too_old` (4.6),
and a plugin's `rate_limited` and `queue_full` (5.13). Such a refusal is of the call. It has no try
number and ends no try, so it says nothing about the use's earlier tries: after a try that ended
`unknown`, the use may still act.

Two daemons keep a record of a use, and each keeps its own through a restart and a handoff. When
one daemon is both, it keeps both records. A first try of a Lua canvas verb handled by its own
daemon, or of a Lua workspace verb when that daemon has no peer links, can share one journal
entry for the binding and the start of work.

For such a try, the daemon can report that it accepted the call before it saves the binding.
It syncs the binding and the started record together before the verb acts. If that write fails,
the verb does nothing. The daemon appends the binding and the acting record together again at
the end, reports the result, and batches the sync with the next journal write or an idle flush.
It flushes pending endings on a clean stop or handoff. A crash before the start is synced can lose
the submission, which has done no work. If the start survives and the ending is lost, recovery
reports `unknown` with `interrupted`, even if the caller saw a different ending. A repeat under
that operation name cannot act again.

**The daemon that was asked** is a plugin's own daemon, or the one a program connected to. It
keeps the *binding*: the name, its verb and target, the daemon that will act, an id for the use
that no other use has, the current try's number and deadline, and how that try stands: not sent,
sent, cancel wanted, or ended with the ending the caller was told. For a plugin the binding is in
the plugin's store. Its rules:

1. Except for the local tries above, it writes before it acts on what it wrote: the binding before
   it sends anything, "sent" before it sends a try, a cancel before it sends that, and an ending
   before it tells the caller. A
   write that fails stops the step it was for: an unwritten binding or "sent" ends the try
   `gave_up` with `cannot`, an unwritten cancel is not sent, and an ending is told all the same. It
   handles the calls, cancels and endings of one caller's operation one at a time, whatever
   connections they come over, so two calls at once cannot begin two uses.
2. It refuses `operation_reused` from the binding, and sends every try and cancel of a use to the
   daemon the binding names, under the use's id.
3. It resends an unanswered try each time a link returns, under the same number and the same
   deadline (apart from the restore shift below). Once the caller has cancelled a try, it resends
   only the cancel, and a try it had not sent by then is never sent.
4. It takes an ending from the daemon that acts only when the ending carries the number of the try
   it is waiting on. It tells the caller each try's ending at most once.
5. A call while a try is in flight is answered from the binding and sends nothing. So is a call
   after an ending that says the use acted or may have: `done`, `unknown` with `interrupted`, and
   every ending at step `then` (4.5). A call after any other ending begins the next try: the next
   number, a new deadline and the call's own fields.
6. It ends a try without hearing from the daemon that acts in three cases only. A try it has not
   sent ends `cancelled` when the caller cancels, and `gave_up` with `unreachable` at its deadline. A
   try it has sent ends `unknown` with `no_answer` at its deadline.
7. The first two of those also need the daemon that acts to owe it no answer under this use. That
   daemon owes one from the moment any try of the use is sent until it has said how the use stands.
   While it owes one, work from an earlier try may still be queued there. So a cancel is sent on
   even when the current try was not, and the deadline ends the try `unknown` with `no_answer`.

**The daemon that acts** keeps one *record* for each use: the highest try number it has seen under
the use's id, the latest deadline it has seen, and how the use stands, which is `queued`,
`started` or an ending. `started` names its step. The daemon writes `started` at step `line` before
its first write to the pane. For a verb with a `then_prompt` it writes step `then` when it sees
the first line take effect, and that the prompt is begun before it types any of it. What it does
with a try depends on the try's number and on the record:

| The try's number is | The record stands at | The daemon that acts |
|---|---|---|
| lower than the record's | anything | does nothing |
| the record's | anything | answers from the record |
| higher, or there is no record | nothing, or an ending that did nothing | takes the try up with its own fields: it checks the guards (4.3), then queues the try or ends it `refused`. A try that is `late` (below) is not taken up: it ends `gave_up` with that reason |
| higher | `queued` or `started` | gives the record the new number and answers `queued` or `started`. The work goes on with the fields and the time left it was taken up with, and its ending is told under the new number |
| higher | `done`, `unknown`, or an ending at step `then` | gives the record the new number and answers that ending, a `done` marked `already` |

The rows are tried in this order, so `late` matters only to a try that would start work, and never
changes an answer from the record. An answer from the record checks no guard
and compares no field, so a repeat of a `done` whose guards would now fail is still answered
`done`.

An ending that did nothing is `refused`, `gave_up`, `cancelled` or `superseded` at step `line`, or
of a verb with one step. The record keeps it, with its number, as the use's last ending. That is
what makes a late copy of the same try do nothing. It does not stand in the way of the next try.
An ending at step `then` is not one of these: the first line took effect, so it is kept as `done`
is and no later try acts.

When the daemon that acts restarts or hands off, what it had queued is gone (3.2). A record at
`queued` then ends `gave_up` with the reason `restarted`. A record at `started` ends `unknown` with
`interrupted` at its step, and one whose `then_prompt` was waiting and not begun ends `gave_up`
with `restarted` at step `then`.

**Cancel** takes back what a use has queued and not typed. It takes back nothing already typed and
erases no record. Cancel is not an intent: it has no operation and no ending of its own, so it can
no longer report `done` for work it did not find. The try it was aimed at ends once, as that try
really ended. A caller cancels only its own operations, and a cancel that finds no try in flight
ends nothing and costs nothing against any limit.

One cancel with no try in flight still sends something. After a try ended `unknown` with
`no_answer`, the daemon that acts owes an answer (rule 7) and may still hold that try's work
queued. A cancel then, and until the answer comes or the caller calls again, makes the daemon that
was asked send a cancel under that try's number and deadline. It changes nothing in the binding and
tells the caller nothing more, because that try has ended. The daemon that acts treats it as any
cancel, by the table below. It is sent once. If no link is up it is lost, and the queued work is
given up when its own time runs out (below).

The daemon that was asked ends a try `cancelled` by itself only under rules 6 and 7. Otherwise it
sends a cancel that carries the try's number and deadline, and the try stays in flight to its
caller until an ending comes or its deadline passes. What the daemon that acts does with a cancel:

| The cancel's number is | The record stands at | The daemon that acts |
|---|---|---|
| lower than the record's | anything | does nothing |
| the record's | an ending that did nothing | answers that ending |
| the record's or higher | `queued` | drops the queued work. The record becomes that number, `cancelled` |
| higher, or there is no record | nothing, or an ending that did nothing | the record becomes that number, `cancelled` |
| the record's or higher | `started` at step `then`, with the prompt not begun | drops the prompt. The record becomes that number, `cancelled` at step `then` |
| the record's or higher | `started` otherwise | gives the record the number. The try ends as it really ends, and that ending is told |
| the record's or higher | `done`, `unknown`, or an ending at step `then` | gives the record the number and answers that ending |

So a cancel that overtakes its own try leaves `cancelled` on the record, and the try, arriving
late, is answered `cancelled`. A cancel for an earlier try cannot withdraw a later one.

**`forget`** (5.4) is a cancel, as above, for the try the use has in flight or for the one that
ended `no_answer`, and it frees the name at once:
the next call under the name begins a new use, with a new id, which the daemon that acts takes for
a different operation. The old use keeps its binding until its try has ended, so its cancel is
still carried and its ending is still written. A caller that wants to act again after an ending
that rule 5 answers from the binding forgets the name, or uses a new one.

**How long a use lasts.** A record cannot be kept for good, and forgetting one that says the use
acted would let a later try act again. Three rules prevent that:

- The daemon that acts keeps a use's record until 48 hours after the latest deadline it has seen
  under the use, in a try or a cancel.
- While the daemon that acts owes an answer (rule 7), the daemon that was asked gives no try of
  the use a deadline later than 24 hours after the deadline of the first try the answer is owed
  for. A call that comes after those 24 hours ends the use and begins a new one.
- A try is `late` when it would start work more than 12 hours after its deadline, by the clock of
  the daemon that acts. A `late` try starts none.

So when the daemon that acts forgets a record, every message sent under that use is `late`, and
nothing more is sent under it. The cost is
stated plainly: a caller that hears nothing from another machine for a day, and then calls again,
begins a new use, which acts even if the old one had acted unseen. Its tries in between all ended
`unknown`.

**A deadline on two clocks.** A try's deadline is a time on the clock of the daemon that was
asked, and the two daemons' clocks can differ: a container on a machine that has slept can be
minutes or hours off. So a try is carried with two values, its deadline and the time it had left
when that copy was sent, and the daemon that acts uses each for one thing:

- It gives up a queued try when the time left has run out, counted on its own clock from the moment
  it took the try up. It never compares its clock with the deadline to decide that, so a clock that
  differs shortens no queue's wait and lengthens none. A copy the link delivered late waits the time
  it had left when it was sent, as a verb's `give_up_after_ms` does today.
- It uses the deadline only for `late` and for how long it keeps the record.

While the clock of the daemon that acts is less than 12 hours ahead of the other's, or behind it by
any amount, a caller sees nothing of the difference. Past 12 hours ahead, every try carried to that
daemon ends `gave_up` with `late`. No difference between the two clocks lets a use act twice. The
48 hours, the 24 and the 12 are all counted by one daemon against deadlines the other one wrote, so
they need no agreement between the clocks. What they need is that neither daemon's own clock is set
back by 12 hours or more.

When a daemon restarts, its verbs wait until saved panes finish restoring so a try is not refused
`no_pane` for a pane still on its way. Once restore ends, each in-flight try that was not already
due when restore began has its deadline shifted forward by the restore's duration (capped at the
24-hour owed limit above), including a try whose caller passed an absolute time (`give_up_at_ms`).

The daemon that was asked keeps a binding for 24 hours after its last try ended. The Lua runtime
keeps a plugin's bindings in the plugin's store for that long and for as long after as the pane
the verb was about is not forgotten. So a plugin says something once for a dialog by naming the
operation for the dialog. However long the dialog stays up, a repeat does nothing:

    zeno.post{ to = "@human", track_reply = true,
               operation = "blocked:" .. pane.pane .. ":" .. pane.block.number,
               about = pane.pane, body = ... }

A plugin keeps at most 64 remembered operations for each pane and 2048 in all. Past either, the
oldest is forgotten and `zeno plugin status` says so. For a post, the group's home keeps the
record in the post's own log entry, as today.

A Lua call that names no `operation` gets a name no other call will ever have, so no later call
repeats it. It is a use like any other to both daemons, so one call resent across a lost link acts
once. Today's `#1`, `#2` names, which restart at a reload and collide with what is still in flight,
are gone.

A caller that wants at least once, where it accepts a second copy over none, answers `unknown`
with a new operation.

**What these rules hold.** In every order of events the model can reach:

1. A use acts at most once. The daemon that acts writes a use's first line, or appends its post,
   at most once, and types its `then_prompt` at most once and only after that line.
2. A try ends at most once for its caller.
3. `done`, and any ending at step `then`, is said only of a use whose first line was written.
4. Once an ending that did nothing is said of a try, nothing acts under that try's number or a
   lower one. The use acts later only under a higher number, which exists only if the caller
   called again. A cancel answered `cancelled` at step `line` is this case: the cancelled try
   never acts.
5. Once the caller is told an ending that rule 5 answers from the binding, that try is the use's
   last. So no repeat is ever answered with anything else.
6. A pane verb's first line is written only while its `expect` holds at the daemon that acts. This
   is the check before a write of 4.3. It says nothing of `unless`, which is checked only when a try
   is taken up, of a `then_prompt`, or of a post, whose guards narrow a race and do not close it
   (4.3).

`unknown` promises nothing about whether the use acted. Every try's ending is written, since its
deadline ends it if nothing else does (rule 6), but the checker does not check that, and telling
the caller can be lost at a restart (5.4).

The model has a switch for rule 1, for rule 6's limit on ending a sent try `cancelled`, for rule 7,
for the number comparisons in the two tables, for each kind of ending the record keeps, for writing
`started` first, for the guard check before a write, for the order the first two rules of how long
a use lasts give, in which the daemon that acts forgets a use only when it owes no answer or nothing
more is sent under it, and for the third of those rules. With any one switched off, the checker
finds a counterexample to the properties (`docs/models/README.md`).
The tests of these rules, on one machine and across two, hold the six properties.

### 4.5 How a verb ends

A verb ends once, in one of these ways:

| Outcome | Meaning | In the API |
|---|---|---|
| `done` | it happened. `already` is true when it had happened before under this operation | DONE, ALREADY_SO |
| `refused` | it did not happen, and `reason` says why in one word | REFUSED |
| `gave_up` | it was taken up or waiting to be sent, and was given up before it acted. `reason` says why: its time ran out, the daemon restarted, or the machine could not be reached | `IntentEnded` (6.2) for a queued verb, REFUSED for any other |
| `cancelled` | its caller took it back | `IntentEnded` |
| `superseded` | a person's or a program's request replaced it | `IntentEnded` |
| `unknown` | it may have happened | UNKNOWN |

`step` names the step the outcome is about, for a compact or clear that did not end `done`: `line`
is its first line, and `then` is its `then_prompt`. With `step` `then` the first line took effect.
The two steps follow one rule. `refused`, `gave_up`, `cancelled` and `superseded` are said of a step
only while it has written nothing. Once a step's text is in the prompt and may yet be taken, it
ends `unknown` with `interrupted`, whatever stopped the daemon: a guard, a changed generation, the
deadline or a restart. So a `then_prompt` never typed ends `refused` at step `then`, and one left
in the prompt ends `unknown` at step `then`.

A try that was sent to another machine and not answered also ends `unknown`.
`unknown` has two reasons, and they differ in what a repeat does:

| Reason | Who is unsure | A repeat |
|---|---|---|
| `no_answer` | the daemon that was asked: no ending came by the deadline | begins the next try, which is sent. The record at the daemon that acts decides: the try is carried out when the use's last try did nothing or never arrived, and is otherwise answered from the record (4.4) |
| `interrupted` | the daemon that acts: it restarted partway, or left the line in the prompt | is answered `unknown` from the binding, and nothing is sent. Only a new use tries again, which a plugin gets with `forget` (5.4) |

`give_up_after` defaults to ten minutes for every verb, and sets a try's deadline when the try
begins. A resend is the same try: the same number and the same deadline (shifted only if pane
restore held the daemon back after a restart, 4.4). A repeat by the caller after an ending is the
next try: the next number and a new deadline. For a plugin, a repeat after `no_answer` is sent no
sooner than `retry_at_ms`, which a `no_answer` ending carries like any ending that did nothing
(5.4).

`lost` is gone. Today it means the link to another machine dropped, and each plugin answers it
with `zeno.retry`. Now the daemon that was asked resends the try when the link returns, always
to the daemon the use is bound to, and the caller hears one ending. At the deadline a try that was
never sent ends `gave_up` with the reason `unreachable`, unless the daemon that acts still owes an
answer for an earlier try (4.4, rule 7), and a try that was sent and not answered ends `unknown`
with `no_answer`. A try counts as sent once it has left the daemon that was asked: one still waiting
for a slow link at its deadline was never sent, and never is.

Reasons a verb can end with:

| Reason | With | Verbs | Meaning |
|---|---|---|---|
| `guard` | `refused` | all | a guard failed; `guard` names it |
| `invalid` | `refused` | all | a field was wrong; the message says which |
| `no_pane` | `refused` | pane verbs, post with `about` | no such pane |
| `no_agent` | `refused` | compact, clear, type, mark_unread | the pane runs no agent |
| `cannot` | `refused` | compact, clear, type | the harness has no such line, or its prompt cannot be read (`Pane.can`) |
| `cannot` | `refused` | send | the pane's agent is restarting, or its program has stopped reading and more input waits than the daemon holds |
| `not_ready` | `refused` | send | the agent's prompt holds a draft, and `append` is not set |
| `no_method` | `refused` | call | the pane's type has no method of that name; the message lists those it has |
| `no_type` | `refused` | new | no type of pane has that name |
| `limit` | `refused` | new | the machine has as many panes whose type runs code as `max_typed_panes` allows |
| `failed` | `refused` | call | the method says that nothing happened, and its message says why |
| `call_loop` | `refused` | call | a method of the pane led to this call, so it would wait for itself |
| `cannot` | `refused` | call | the code of the pane's type does not run |
| `cannot` | `refused` | new, rename, quiet, mark_seen, hide, show, restart, canvas_open, canvas_write | the daemon could not do it as things stand: a restart of an agent that reported no session, a hide of a pane in a tab two machines hold, a write to a pane that holds no canvas. Its log says which |
| `pending` | `refused` | compact, clear, type | something of that kind is already queued (4.3) |
| `no_group` | `refused` | post, ring, group verbs | no such group |
| `exists` | `refused` | msg.group_new | a group has the name already |
| `not_member` | `refused` | post, ring, group verbs | the participant is not in the group, or a name to add means nobody |
| `policy` | `refused` | post | the group's policy does not let this author post this way |
| `policy` | `refused` | group verbs, from a program | the group's `membership` does not let the participant change it |
| `quiet` | `refused` | post to the person with `about` | the pane is quiet and has no parent. A helper is quiet because it is a helper, and a post about one is not refused for it, as today |
| `nothing_held` | `refused` | ring | the member holds nothing unread |
| `woken` | `refused` | ring | the member was already rung for what it holds |
| `busy` | `refused` | close with `with_parent` | the pane is not at rest, an agent is starting in it, or a person took it over |
| `busy` | `refused` | mark_unread | the pane's agent is not idle, so it has no finish to mark |
| `operation_reused` | `refused` | all | 4.4 |
| `peer_too_old` | `refused` | all | the pane's daemon is an older build that cannot check this verb (4.6) |
| `needs_window` | `refused` | actions | 5.11 |
| `rate_limited`, `queue_full` | `refused` | all, from a plugin | 5.13 |
| `not_ready` | `gave_up` | compact, clear, type | the prompt never became ready |
| `not_ready` | `gave_up` | send | the deadline passed before it was typed |
| `unreachable` | `gave_up` | all | the machine could not be reached, and nothing was sent |
| `restarted` | `gave_up` | compact, clear, type | the daemon restarted or handed off while the verb was queued |
| `late` | `gave_up` | all | the try would have started work more than 12 hours after its deadline, by the clock of the daemon that acts (4.4) |
| `no_answer`, `interrupted` | `unknown` | all | above |

A verb that made or changed something says what on its `done` ending:

| Verb | Its `done` ending carries |
|---|---|
| new | `pane` and `callsign`, of the pane it made |
| call | `result`, what the method returned, absent when that is nothing, and the pane's `revision` once it had |
| reopen | `pane` and the `callsign` it came back with |
| adopt | `helpers`, the ids of those that changed parent |
| canvas_open | `pane` and `callsign`, of the canvas it made, and the `revision` its document began at |
| canvas_write | the `revision` the write became |
| restart | the `program` it ended, whether that was `killed`, and the line `typed` to resume the session |

The daemon that acts keeps these with the ending, so a repeat of the use is answered with the same
pane and nothing is made twice. `restart`, `new`, `reopen` and `canvas_write` end `unknown` with
`interrupted` when the daemon acted and cannot say the work finished: the agent was ended and not
resumed, the pane's command started and the pane was lost, the pane came back and the keyboard could
not be put on it, or the document's file was replaced and not synced.

`reopen`, since Lua API 0.10, takes no guards, since a closed pane has no live state to check. It
goes to the daemon that remembers closing the pane, or to `machine`. With `focus` it goes to the
workstation's daemon, which has that daemon reopen the pane and then focuses it.
`zeno.pane.reopenable()` reads the panes it can bring back, here and on linked machines, the last
to close first, as the API's `pane.reopenable` does. A record it returned names its own daemon. A
pane closed out of a tab that still holds panes on other machines reopens in a tab of its own, since
only a window can put a pane back among them.

`adopt`, since Lua API 0.10, goes to the workstation's daemon, which is linked to every machine. A
daemon whose link to it is down acts itself. The daemon that acts finds the helpers and refuses,
before it changes any, when:

- a pane named is not open (`no_pane`); a pane in `helpers_of` may have closed
- the pane is no helper, `helpers_of` has none, or the new parent is one of the helpers or below one
  at any depth (`cannot`)
- a helper's machine is out of reach (`unreachable`) or older than protocol 1.28 (`peer_too_old`)
- the new parent, or a pane above it, is on a machine out of reach (`unreachable`), since that
  machine could be making it a helper of the pane adopted here

It then has each helper's daemon change that helper in turn. When one cannot after others have, or
the new parent closes meanwhile, the verb ends `unknown` with `interrupted`, and its `message` names
the helpers handed over. A helper given to a parent that closed is an orphan, as when any parent
closes. One daemon runs its adoptions one at a time, so two cannot make two panes
each other's helper.

`session_changed`, `context_changed`, `pane_changed`, `not_at_rest`, `not_orphan`,
`holding_changed`, `first_changed`, `block_changed`, `already_told`, `parent_busy`,
`recipient_busy`, `kept_elsewhere` and `holding` are gone. Each was a guard failing under a name of
its own, or a repeat that operations now answer as `done`, `already`.

### 4.6 Other machines

A verb about a pane on a linked machine is carried to the daemon that runs it, with every field and
guard, the use's id, the try's number, its deadline and the time it has left, and its ending comes
back under that number (4.4). A cancel carries the same id, number and deadline. This holds for
the pane and conversation verbs of 4.1 and for cancel, from a plugin and from a program alike.
Section 4.1 names four program requests that keep their existing operation rules. `new` is carried to the daemon its `machine` names, and
`canvas_open` to the daemon that runs the pane it is opened `beside`. The daemon that was asked never
acts on such a pane and checks none of its guards, and the daemon that acts never hears the
operation's name, only the use's id. Today a post with guards whose group is kept elsewhere, a
`tell_maker` from a far helper, and a `close_orphan` with its guard are refused at the daemon that
was asked. `plugin.run_action` is carried today, but arrives without who called it (5.11).
A program's post is the exception: the daemon asked makes it, since no machine may post as another
machine's person, and the machine that runs the `about` pane checks the guards on it.

If the group's home never answers a post, the daemon can resend it while the home still
remembers the operation ID. After 47 hours from the first send, a lost post ends as
`unknown` with `interrupted`, even if the caller's deadline has yet to pass. A repeat
under the same retained operation ID returns that ending.

Two linked daemons can be different builds: a daemon that is already running is adopted as it is,
and replaced only when a newer app takes over its panes. So:

- What one daemon sends another is defined in the daemon protocol and sent only to a daemon whose
  protocol minor has it (6.5).
- A verb for a daemon older than that is refused `peer_too_old` by the daemon that was asked. It
  is never sent in an older form that would leave out a guard or the operation.
- Having the envelope is not enough: a decoder that ignores a guard it does not know would act
  unguarded. The daemon protocol's schema records the minor each field and enum value came in, and
  the daemon that was asked refuses `peer_too_old` when the request sets one, nested in `expect`
  included, that is newer than the peer's minor.
- An older daemon's panes and groups are still shown, without the fields it does not send, from the
  first build that has pane types, protocol 1.32. A daemon older than that is shown as `too_old`
  until it is replaced (Fencil: `linked-daemons-older-than-the-feed`).

### 4.7 Workspace verbs

The workstation daemon owns windows, tab membership and order, and focus. The daemon running
a pane still owns its process and the layout of its tab. Workspace verbs use the operation
journal. An operation submitted to a linked daemon goes to the workstation over its live home
link. The workstation checks the request and asks each pane's daemon to change any layout it owns.
An older peer is refused as `peer_too_old`. A request with no reachable workstation explains
which link or workstation is missing.

| Verb family | Lua functions under `zeno` | What changes |
|---|---|---|
| Window | `window.new`, `window.close`, `window.forget`, `window.focus`, `window.set_frame`, `window.set_sidebar` | Create a window, close it and retain its tabs, remove a closed window and its idle shells, bring it forward, record its rectangle, or show or hide its sidebar |
| Tab layout | `tab.new`, `tab.focus`, `tab.reorder`, `tab.rename`, `tab.color`, `tab.close`, `tab.hide` | Create, select, place, name, color, close or hide a tab |
| Tab zoom | `tab.zoom`, `tab.unzoom` | Choose ordered tiled panes to show, or show all of them |
| Pane layout | `pane.focus`, `pane.move`, `pane.resize`, `pane.set_rect`, `pane.set_font_size` | Select a pane (restoring and raising a float), move or float it without moving its process, move a tiled pane's divider or even a tab's tiles out, resize a floating pane, or size a pane's text |
| Batch | `workspace.batch` | Apply several of the verbs above as one try |
| Conversation | `msg.open`, `msg.close` | Show the person a group's conversation in a pane, or close that pane (5) |

These verbs accept the operation options of 4.3 and 4.4. A pane guard checks the pane the request
names, or the selected pane of the tab it names. A request that names neither, a creation included,
is checked against the pane with the keyboard in the addressed window, or in the focused window when
it addresses none. That is the window's floating pane when the keyboard is on one. A guard that needs
a pane is refused when there is none, and by `msg.open` and `msg.close` always. For `pane.new` with
`split`, the guard checks the pane it splits: the one `beside` names, else the selected pane of the
tab even when a floating pane has the keyboard.

`tab.new` takes its machine and directory from the pane its guard would check. With a `machine` and
no `pane`, it takes the directory only from a pane on that machine: the one with the keyboard, else
the active tab's selected pane. Lua creation calls require `operation`.
`window.new` returns the window ID. `tab.new` returns the tab ID, pane ID and callsign. Listeners
hear completion through `intent.ended`, and a yieldable handler may await the same result.

`window.new`, `window.focus` and `tab.focus` can succeed while the app is off. The daemon records
the change and the next attach applies it. Closing keeps the window's tabs and clears its focus.
The last open window refuses to close. With an app attached, the command waits for the shell
to confirm the close, so a modal sheet can keep the window open. A window frame uses logical
points from the primary display's top left. Its optional display is a display ID. Frame writes
preserve full-screen state and return `unsupported` on a platform that cannot position windows.
`tab.hide`, since Lua API 0.10, takes a tab out of its window with its panes still running. The
workstation finds every machine holding part of the tab before it hides any, and refuses when one
is out of reach or too old to hide its part. A tab already hidden ends `done` with `already`.
`pane.show` brings back the part on that pane's machine. In a batch, a later change naming the
hidden tab or a pane in it refuses the batch.
`pane.set_font_size`, since Lua API 0.10, takes whole points from the configured size, held to 64
either way, or `larger`, `smaller` or `reset`. The workstation keeps each pane's size and an open
window takes it. The app and a plugin can size different panes at once and both sizes stand; when
both size one pane, the app's stands.
`window.set_sidebar` shows or hides a window's sidebar, and with `width_points` sets its width,
held to 140 to 480 points. The window record reads both back as `sidebar` and
`sidebar_width_points`.

`workspace.batch` takes up to 64 changes. Each is a verb, a target and the options its own call
takes, either named in the change or, since Lua API 0.9, as a table in third place:

```lua
zeno.workspace.batch({
  { "tab.zoom", tab_id, panes = { pane_id } },
  { "pane.move", pane_id, { tab = tab_id, split = "right" } },
})
```

An option given both ways, a third element that is not a table and an element past the third
raise an error that names the change and both shapes. The batch holds the verbs above except
`window.new`, `window.close`, `window.forget`, `tab.new`,
`tab.close`, a `pane.move` with `new_tab` and another batch, since a later change could not name
what those make. The
workstation checks every change before any takes effect: it rehearses the changes to frames,
sidebars, focus and tab order on a copy of the workspace, and checks that each tab, zoomed tile
and pane exists, that a tab color is one a tab takes, that `pane.set_rect` names a floating
pane, and that a `pane.resize` names a tiled pane with a divider to move. A batch with one bad
change changes nothing, and its refusal begins `change N (verb):`.
The check does not rehearse `pane.move`, so a zoom, a `pane.resize` or a `pane.set_rect` after one
is judged when it runs, as is a `pane.resize` after a zoom, which decides the dividers on screen. The changes run in order. Each run of consecutive changes to frames, sidebars, focus and
tab order is written in one commit, which the app receives as one workspace and lays out once. A
zoom, name, color or pane move is written to the tab part of the machine holding it, as its single
verb would be. A change that fails after an earlier one took effect, such as one whose link
dropped, ends the batch `unknown` with `interrupted`, so the operation is not tried again. A guard
on a batch is about the pane its first change is about, and a commit refuses if that pane is no
longer the one the guard was checked against.

`tab.reorder` accepts one of `before`, `after`, or a one-based final `index`. An omitted selector
appends. An omitted destination window uses the tab's current holder. Reordering within the same
window preserves its shown tab. A tab moved to another window keeps its identity.

`pane.move` accepts a target tab, a window's active tab, or a cardinal split beside the selected
pane. It also floats, minimizes, restores, and tiles panes through `floating`, `scope` (`"tab"`,
the default, or `"window"`), `rect` (fractional `{ x, y, w, h }` within the tab or window), and
`minimized`. Since Lua API 0.10, `onto` names a pane to go beside instead: with `split` the moved
pane lands on that side of it, in its tab. Without `split`, two tiles of one tab trade places, and
a pane from another tab lands to its right. `onto` takes no `tab`, `window` or floating option, and
refuses a floating pane as its target. `new_tab = true` moves the pane into a tab of its own in the
window that shows it, named by `name`, and returns the tab's ID as `tab.new` does. The window goes
on showing the tab it showed. `new_tab` takes no other destination and is refused for a pane
floating over a window, which is tiled first with `floating = false`.

`pane.resize` (Lua API 0.10) changes how a tab's room is shared among its tiled panes, as
`zeno pane resize` does. `direction` (`left`, `right`, `up` or `down`) moves a divider that way:
the nearest one on that side of the pane, else the nearest on the other side. `by` is how far, as
a share of what the divider divides, above 0 and below 1. Without it the divider moves 0.05, and
one resize moves it 0.5 at most. A divider stops a tenth of its split from either edge, and a
resize that moves nothing ends `done` with `already`. A pane with no split on that axis is refused. `equalize` takes `"tab"` (or `true`),
`"row"` or `"column"` and takes no `by`: every tile of the tab comes out the same size, or the
tiles beside the pane, or the ones above and below it. Give `direction` or `equalize`, not both.
A floating pane and the quick terminal are refused.

```lua
zeno.pane.resize(pane, { direction = "right", by = 0.1, operation = "wider" })
zeno.pane.resize(pane, { equalize = "tab", operation = "even" })
```

`pane.set_rect` updates a floating pane's fractional rectangle and refuses tiled
panes. `pane.focus` on a floating pane unminimizes and raises it before focusing its window, and
records `focused_float` for a window-scoped float so `zeno.pane.focused()` returns it. `pane.new`
accepts the same placement fields (`tab`, `window`, `split`, `floating`, `scope`, `rect`,
`minimized`) and routes placed creates through the workstation daemon. Since Lua API 0.10, with
`split` it also takes `beside`, the pane to split in place of the tab's selected one, and `ratio`,
the share of the split that pane keeps, above 0 and below 1. `beside` says which tab, so it takes
neither `tab` nor `window`. Floating operations refuse
the quick terminal, out-of-window bounds, and contradictory combinations such as `floating = true`
with `split`.

In `pane.new`, `tab` is a tab's ID, or a pane's ID for the tab that pane is in now. With
`scope = "window"` it means the window holding that tab, and a pane that floats over a window means
that window. An ID nothing has is refused as not found, and a hidden pane is refused because no
window holds it. With neither `tab` nor `window`, the new pane goes to the focused window.
`pane.move` refuses `tab` with `scope = "window"`. With no `window`, it floats a pane over the
window it already floats over, else the one holding its tab, else the focused one.

## 5. The Lua API

### 5.1 A plugin

A plugin is a directory with `plugin.toml` and `init.lua`, or the person's own `init.lua`, which
is the plugin named `user`. Its layers, in the order they load and in which a later one replaces
an earlier one of the same name, are unchanged: built-in, package, the person's `plugins/`, `user`.
A package plugin replaces a built-in one only when `[packages.<name>] replaces` in `config.toml`
lists its name.

Code loaded with `zeno lua --watch` is a plugin of a fifth layer, `ephemeral`, that takes no
other plugin's name, is kept in memory only, and so has no store that outlives it
([`lua-plugins.md`](lua-plugins.md), section 5.3).

**A plugin is its name and where it came from**: the layer, and for a package its repository and
the directory of it the package is in.
That identity owns the plugin's store, its operations (4.4), the banners it raised (5.9) and the
endings and answers delivered to it. A plugin that replaces another of the same name starts with
an empty store and none of the other's operations, and the replaced plugin's are kept untouched
for when it loads again.

A store written before this change is named by the plugin's name alone. At the first load after
the change, the plugin of that name in the highest layer takes it, since that is the plugin that
was reading it, with its durable timers.

Each plugin runs in a Lua state of its own. Its process and file calls reach the machine where that
state runs (5.15). The Lua standard libraries include `os.time`, `os.date` and `os.clock`.

### 5.2 Events

`zeno.on(kind, opts, fn)` registers a listener, and `opts` may be left out. `kind` is one kind,
a list of kinds, or a prefix ending in `.*`. A built-in kind no daemon sends is an error at load,
so a listener can no longer wait forever on `pane.turn` as it can today. A kind under `plugin.` is
checked only for its form, since the plugin that emits it may load later or not have emitted yet.

Every event table has `kind` and `at_ms`. An event about a pane has `pane`, its id. An event about
a group has `group`. An event's own fields never reuse those four names. Nothing else is on every
event: `owned`, `session`, `context` and `rev` are gone, and a handler reads the pane with
`zeno.pane(ev.pane)`.

A plugin hears events in the order they happened, and its listeners for one event run in the order it
registered them. Two plugins that hear the same event may act on it in either order, since each runs
on its own.

| Kind | Sent when | Fields |
|---|---|---|
| `pane.opened` | a pane appears, or a closed one is reopened | |
| `pane.closed` | a pane closes | `reason`: `exited` or `requested`; `by` when the closer said who; `last`, the pane's record as it closed |
| `pane.forgotten` | a closed pane can no longer be reopened | |
| `pane.changed` | any field of a pane's record changes, except `title` and `last_input_at_ms` | `changed`: the names of the top-level fields that changed |
| `pane.state` | `state`, `state_source`, `in_reach`, `rest`, `block`, `wait`, `crash` or `asks` changes | `from`, `to`, `from_source`, `source` |
| `pane.facts` | a fact changes | `changed`: the facts' names |
| `pane.session` | `session`, `context_generation` or `compacting_itself` changes | `from` and `to`, the session ids, equal when the session stayed; `change`: `new`, `cleared` or `compacted`, absent when only `compacting_itself` changed |
| `pane.harness` | `harness` or `can` changes | `from`, `to` |
| `pane.moved` | `directory` changes | `from`, `to`; either is nil where the pane had none |
| `pane.unread_input` | `unread_input` appears, changes or clears | |
| `pane.turn` | `turn` or `work` changes | `by` |
| `pane.parent` | `parent` or `orphan` changes | |
| `pane.type_event` | the pane's type tells of an event, or changes one of its fields | `event`, the event's name, and `value`, its fields; or `field`, the name of the field that changed; `revision`, the pane's once it had happened |
| `msg.posted` | a post is kept in a group | `entry`: the log entry (3.4), its post's `body` cut to 4 KiB |
| `msg.answered` | the person answers a tracked post from this plugin | 5.9 |
| `msg.read` | a member's place moves | `member`, `place` |
| `msg.holding` | a holding begins, changes or ends | `member`, `holding`: the record, or nil when it ended |
| `person.reach` | the person comes into or goes out of reach | `in_reach` |
| `machine.changed` | a linked machine's state changes | `daemon`, `state`: `current`, `restoring`, `catching_up`, `unreachable` or `too_old` (6.5) |
| `intent.ended` | an intent this plugin submitted ends | 5.4 |
| `timer` | a durable timer comes due | 5.6 |
| `config.changed` | this plugin's settings change | |
| `resync` | events were dropped, or the plugin was turned on | `dropped`: how many |
| `daemon.started` | once after the first load | `how`: `fresh`, `restored` or `handoff` |
| `plugin.<id>.<namespace>.<name>` | another plugin calls `zeno.emit` | `plugin`, `namespace`, `name`, `value` (3.6) |

A linked close carries the same fields when the owner speaks API 0.14 or later. Catch-up can
recover them from the owner's most recent 256 closes.

A change fires `pane.changed` and also the narrower kind that covers the field, so every field a
plugin can read has an event that announces it, apart from two quiet ones: `title` and
`last_input_at_ms` change with no event, and a plugin reads their current value when something else
runs it. One report that changes several fields fires each kind once, and `pane.changed` once with
all of them.

Changes from today's kinds and fields: `pane.agent` becomes `pane.harness` and `pane.unread`
becomes `pane.unread_input`, after their fields. `pane.lifecycle`, `pane.wait`, `pane.rest`,
`pane.orphaned`, `busy.changed`, `link.changed` and `intent.done` are gone: the first five
announced fields that `pane.changed`, `pane.state`, `pane.turn` and `pane.parent` now announce for
every pane, `link.changed` is `machine.changed`, and `intent.done` is `intent.ended`. `msg.posted`
carries the entry where it carried `seq`, `from`, `to` and `body` flat, and `msg.read` says
`member` and `place` where it said `by` and `through`. A plugin event carries its payload under
`value` where it was spread over the event's own fields, so a payload may use any key.

A daemon that takes over from another fetches each group kept on a linked machine again. It tells
`msg.posted` only for the posts past the furthest one a member on this machine had read, so a
plugin does not hear a group's whole log again, and still hears what was posted meanwhile. It
tells `msg.read` only for what a member reads from then on.

`opts` narrows a listener: `pane` (an id or callsign), `harness`, `group`, and `scope`. `scope =
"local"`, the default, hears events about panes this daemon runs and groups it keeps. `scope =
"all"` also hears them about panes and groups on linked machines, where today it hears no pane
event from them. `intent.ended` and tracked answers are about the plugin's own calls, so they
reach its listeners whatever `scope` says and wherever the pane or group is.

The runtime delivers events in batches. Everything one report from a pane changed is one batch,
and each record a linked daemon publishes is one. Within a batch every listener runs before any
watch (5.5), and every read a handler makes sees the records as they stand after the whole batch.

Where a plugin is turned off for a pane (`enabled = false` in that pane's settings), the runtime
delivers it no event about that pane and no watch runs for it, and it cancels whatever the plugin
has queued for that pane that has not started. Two kinds are held and delivered when the plugin is
turned on again: `intent.ended` for what had already started, and tracked answers (5.9). The code of a
pane's type is not turned off by another pane's settings, and hears how its own calls end at once.

The workstation also publishes workspace observations. A shell echo of the same focus leaves
the focus identity unchanged. A new daemon or a handoff seeds observation from its initial state.

| Event | Fields |
|---|---|
| `window.opened`, `window.closed`, `window.focused` | `window` |
| `window.frame_changed` | `window`, `frame`, `display` |
| `displays.changed` | `displays` |
| `tab.opened`, `tab.closed`, `tab.focused` | `window`, `tab` |
| `tab.reordered` | `window`, ordered `tabs` |
| `pane.focused` | `pane`, `window`, `tab`, `daemon` |

### 5.3 Reading

| Call | Answers |
|---|---|
| `zeno.panes(filter)` | panes, each a record (3.2). `filter` is described below |
| `zeno.pane(name)` | one pane by id, callsign or participant name, or nil |
| `zeno.groups()`, `zeno.group(name)` | groups (3.4), each with `owned` |
| `zeno.holding(filter)` | holdings (3.5). Filter by `group`, `member` or `pane`. Set `own = true` to include the calling plugin's posts to those panes. |
| `zeno.person` | `{ in_reach }` |
| `zeno.machine` | this daemon: `{ daemon, name, version, home }` |
| `zeno.machines()` | this daemon and each linked one: `{ daemon, name, version, state }` |
| `zeno.now_ms()` | the wall clock |
| `zeno.duration_ms(text)` | `"10m"` as milliseconds |
| `zeno.log.debug`, `.info`, `.warn`, `.error` `(event, fields)` | nothing. Writes a line to the plugin's log, which `zeno plugin status` shows |

**A pane filter** is a table, and a pane matches when every field given does. `zeno.panes`,
`zeno.watch_panes`, `zeno.again` and an action's `when` (5.11) all take one. Since Lua API 0.12 the
four take the same fields, and a list of up to 16 tables, which a pane matches when it matches any
of them.

| Field | Matches |
|---|---|
| `harness`, `state` | the pane's, given one or a list of them. An empty list matches nothing |
| `type` | the name of the pane's type, given one or a list of them: `terminal`, `canvas`, `conversation`, or a plugin's, such as `files.browser` |
| `content` | `shell`, `rows`, `web` or `conversation` |
| `directory` | a pane in this directory or under it. `~/` is the home of the plugin's machine, wherever the pane is |
| `parent`, `helper` | the pane this one is a helper of, and whether it is a helper at all |
| `owned` | whether the plugin's own daemon runs the pane |
| `daemon` | `local` for the machine whose windows show the pane, `remote` for any other, or a machine's name. The plugin may run on either |
| `floating`, `hidden`, `quiet` | whether it is |
| `has_decoration` | a pane any plugin drew a decoration on under this key |
| `tag` | a pane any plugin gave this tag |
| `selection` | whether text is selected in the pane. Only in an action's `when`, since only a window knows |

A field, a `state` or a `content` that does not exist is an error, and names the ones that do. `kind`,
which `type` and `content` replaced, is one too.

A record is read-only, and every read in one handler run sees the same moment. The daemon keeps one
copy of the workspace for every plugin to read, and makes a part of it again only after something in
that part may have changed. So a handler that reads the workspace costs little when nothing has
changed, however many panes and groups there are. `zeno.busy` is gone: whether a post would reach a
participant is its pane's `in_reach`. `zeno.holding` takes a filter table where today it takes a
group's name.

`zeno.windows()` lists saved windows, including closed ones. `zeno.window.focused()` reads the
focused open window. `zeno.tabs(window_id)` lists a window's tabs in order and
`zeno.tab.active(window_id)` reads its shown tab. Omit the argument to use the focused window.
Each tab carries an ordered `zoomed` array of pane IDs. Since Lua API 0.10 it also carries
`layout`, the tree of its tiled panes in the shape `zeno window --json` gives `tabs[].layout`: a
leaf is `{ pane, daemon }`, and a split is `{ axis, ratio, first, second }` with `axis` `"columns"`
(side by side) or `"rows"`, and `ratio` the first child's share. `layout` is nil for a tab with no
tiled pane. `zeno.pane.focused()` reads the live
pane with the keyboard, and `zeno.displays()` reads the last displays reported by the shell.
A daemon without a workspace returns empty lists and nil single records.

### 5.4 Acting

Each verb of section 4 is a call that returns an **intent**: a table that says how that piece of
work stands. The call never returns `nil, reason`. Wrong arguments raise a Lua error.

| Field | Meaning |
|---|---|
| `submission` | a number the daemon gave this try, which its ending also carries |
| `operation` | its operation |
| `intent` | the verb, by its name in 4.1 |
| `pane` | the pane it is about, when it is about one. For `new` and `canvas_open`, the pane it made, once it ended `done` |
| `callsign`, `revision`, `program`, `killed`, `typed`, `result` | what a `done` verb made or did (4.5) |
| `outcome` | nil while it is in flight, then one of 4.5's words |
| `reason`, `guard` | with every outcome but `done` |
| `step` | for a compact or clear that did not end `done`: `line` or `then` |
| `already` | true when `done` was remembered and nothing was done now |
| `attempt` | how many tries in a row under this operation have failed, this one included. A try fails when it ends without `done` for a reason other than a guard |
| `retry_at_ms` | when a repeat will next be submitted (below) |
| `data` | whatever the call passed as `data`, as 5.12 converts it, up to 4 KiB |

Calling a verb again under the same operation is how a plugin says "this should still happen". The
runtime decides what that takes:

- In flight: nothing is submitted, and the same intent comes back.
- Ended `done`, `unknown` with `interrupted`, or at step `then`: nothing is submitted, and the
  intent comes back as it ended, from the binding (4.4, rule 5), with `already` for a `done`.
- Ended `unknown` with `no_answer`: the next try is submitted, not before `retry_at_ms`, and the
  record at the daemon that acts decides whether it acts or is answered from the record (4.5).
- Ended in a way that did nothing: the next try is submitted with the call's own fields, but not
  before `retry_at_ms`, which every such ending and every `no_answer` carries. That is the ending
  plus `retry_after`. Left out, `retry_after` is five seconds and doubles with each ending in a row
  up to five minutes; given, it is used as it is. `retry_after = false` never submits again under
  that operation for an ending that did nothing, and the runtime remembers that as it remembers
  a `done`. An `unknown` with `no_answer` uses the default backoff when `retry_after = false`.
  Two other endings allow a repeat regardless of the requested delay. A `cancelled` try can be
  repeated at once, and one `refused` for `rate_limited` can be repeated after that limit's
  one-minute window. A `gave_up` with `unreachable` waits at least five seconds, however short
  `retry_after` is: it says a machine on the way could not be reached, which a repeat at once
  would only find again.

So an operation is submitted at most once in each `retry_after`, however often it is called and
however it was refused, a refusal made at the call included. A refusal made at the call is not a
try's ending (4.4): it says this call was not taken, and what the use's earlier tries did is as
their own endings said.

The runtime never calls a verb for the plugin. A retry happens when the plugin calls the verb
again, which a watch does (5.5). Outside a watch nothing repeats: an action or a listener that
wants another try hears `intent.ended` and calls again at the ending's `retry_at_ms`, with
`zeno.at`.

**In a pane type's code a verb returns only `operation`.** A handler there is kept or undone whole
(`docs/pane-types.md` 4.1), so the daemon is asked once the handler has ended well, and the call
cannot say yet how it stands. Reading `submission`, `outcome` or another field of a try raises and
says to pass `await = true`. The ending comes as `intent.ended`, to the pane that asked.

**`await = true`** on any verb makes the call wait for the try to end. It returns the intent as it
ended, with the fields `intent.ended` carries. It works in the handler of an action or a command,
and in a load, a task or a method of a pane. It raises a Lua error anywhere else: in a listener, a
watch, a timer or at load, and in a coroutine the handler made. A listener hears `intent.ended`
instead.

- The handler is suspended while the try is in flight. Other handlers of the plugin run meanwhile,
  the plugin's `intent.ended` listeners among them, which hear the ending before the handler goes
  on.
- A call that ends at the call, refused or remembered, returns at once.
- Handlers suspended on an intent and on the person (5.9) count together, 8 for each plugin. The
  call that would be the ninth raises and submits nothing.
- A reload, a disable or a stop of the plugin ends the handler, and its caller is answered that
  the action failed. A handoff answers the caller exit 75, to try again. Either way the intent
  is untouched: it ends as any other, and `pane:intent` reads it.
- The caller of an action or a command stops waiting for its answer after 30 seconds and reports
  that it does not know how the run ended. The handler still goes on when the try ends.

`pane:intent(operation)` and `zeno.intent(operation)` read an intent back without submitting
anything, or nil when nothing is known under that name. A try that ended `unknown` with `no_answer`
may have acted since. When this daemon is also the daemon that acts, the read gives the ending its
record has for that try, so a plugin learns that its line was typed though the pane has closed. The
read tells no `intent.ended` and changes nothing: a repeat still begins the next try.
`pane:expect(...)` builds an `expect` table (4.3).

`pane:forget(operation)` and `zeno.forget(operation)` end the plugin's use of a name (4.4): they
cancel the use as `cancel` does, and the name is free at once. The next call under that name
begins a new use, which is a new operation to every daemon, because the runtime sends each use
under an id of its own making, kept in the binding. The old use's try still ends, as
`intent.ended` says, and its binding is kept until then. After that the old use's ending can no
longer be read by name.
So a plugin says something once for each crossing of a threshold by calling the verb while past it
and `forget` while under it, and a post already kept under the earlier use is never taken for the
new one. `cancel` alone withdraws work and forgets nothing.

**`intent.ended`** is delivered at most once for each try that ends, with the intent's fields on the
event. The daemon records the ending in the binding before delivery, with the local durability
rules in 4.4. If the daemon restarts between that write and the listener, an event for an ending
already kept in the binding is not delivered again. The binding is
where `pane:intent` reads it and a repeated call returns it. A compact with a `then_prompt` ends
once, after the prompt or at the step that failed. A plugin that only repeats its calls from a watch
needs no listener for it. The listener is for logging, and for the plugin that submits once from an
action.

The verbs after `ring` are functions that take the pane as a record, an id or a callsign:

    local made = zeno.pane.new{ operation = "reviewer", helper_of = pane, await = true,
      command = { "acc", "--model", "opus" } }
    zeno.pane.rename(made.pane, "reviewer")
    zeno.canvas.open{ operation = "report", kind = "markdown", body = report, beside = pane }

`zeno.canvas.read(pane)` is a read and no verb: it takes no operation and no guards, and returns
the document as it was last written, with its `revision`, `kind`, `body` and `title`, and an
image's `image_type`. A read of a canvas on another machine uses a short bounded peer timeout
(2 seconds total across send and reply). It returns nil and a reason for a pane with no canvas to
read: `no_pane`, `cannot` for a pane that holds no canvas, `unreachable` when its machine's link is
down or times out, and `peer_too_old` when the machine's daemon is too old to serve it.

`zeno.pane.read(pane, opts)` is a read in the same way, and returns the text of a terminal pane on
this machine or a linked one, under the same 2 second limit for a linked one. With no options it
returns the newest page, up to 4 MiB. `rows` (or `newest`) asks for that many of the newest rows,
`from` with an optional `count` for rows by number, `turn = true` for what the agent printed since it
last went to work, and `find` for the rows where a literal text starts. A call gives one of these,
and one that gives two raises an error. Its reasons are `no_pane`, `invalid` for a pane with no
terminal, `cannot` when no turn has started, a search matches too much or the result does not fit
the plugin's memory, `unreachable` and `peer_too_old`.

`zeno.pane.call(pane, method, args)` runs a method that the pane's type declares
([`pane-types.md`](pane-types.md), section 8). The daemon that runs the pane checks the arguments
first. The ending that is `done` has the method's `result`, at most 64 KiB as JSON, and the pane's
`revision` once it had ended. A method that says nothing happened ends `refused` with `failed`, so it
may be called again under its operation. One that was stopped partway ends `unknown` with
`interrupted`, and a repeat does not run it again. A caller that stops waiting does not end the
method. A cancel asks it to end, and the method says how it ended. The operation is bound to the pane
and the method together.

`zeno.pane.call_latest(pane, method, args)` is no verb. It is for a pane that follows another, has no
operation and no ending, and is kept only in memory. The daemon that runs the pane carries out one at
a time and keeps the newest that waits. Of those on their way to another machine it is the newest too.
The newest call to a pane that `view:open_pane` is still opening waits for the pane. It returns true, or
nil and the reason it was dropped. In a pane type's handler it always returns true, since the call goes
out with everything else the handler sends, once that has succeeded.

`zeno.pane.describe(pane)` and `zeno.pane.get(pane, field)` are reads in the same way, under the same
limit for a linked machine. The first returns what the pane's type declares, and the second
`{ fields, revision }`: the fields the type makes public, or only `field`, and the pane's revision
([`pane-types.md`](pane-types.md), section 8). A terminal has neither fields nor a revision, which is
no failure. Their reasons are `no_pane`, `invalid` for a field the type does not have, `cannot` when
the result does not fit the plugin's memory, `unreachable` and `peer_too_old`.
`zeno.pane.items(pane, list, opts)` reads the items of a list in a pane of rows in the same way, but
waits up to 5 seconds for the list, which may come from another machine. It is `invalid` when the pane
has no such list. In a pane type these three wait, as `zeno.pane.read` does, unless this daemon holds
the answer ([`lua-plugins.md`](lua-plugins.md) says when it does).

`zeno.canvas.reload(pane)`, `zeno.canvas.back(pane)`, `zeno.canvas.forward(pane)` and
`zeno.open_url(url)` are no verbs either. Each asks the attached window once, is never retried, and
returns true, or nil and a reason. `no_answer` means the window may have done it
([`lua-plugins.md`](lua-plugins.md#url-and-image-canvases-and-opening-a-page) lists the reasons).

`zeno.msg.history(group, opts)` is a read in the same way, and returns a page of a group's log, for a
group this daemon holds or one a linked daemon keeps. It is the page the API's `msg.history` gives,
with at most `limit` entries: 100 when left out, and never more than 1000. `after` and `before`
leave out the entries they number. When more entries match, the newest are kept and `more` is true.
Its reasons are `no_group`, `cannot` when the page does not fit the plugin's memory, `unreachable`
and `peer_too_old`. A deleted group is a page with `deleted` true, not a failure.

The group verbs (`zeno.msg.group_new` to `zeno.msg.resume`) take `operation`, `await` and
`give_up_after` and no guards, and only `group_new` requires an operation. A plugin acts as Zeno,
so a group's `membership` does not hold it, as a group's policy does not hold its posts: a plugin
that makes a group only its director may change can still change that group. A program acts as the
participant it names and is held to `membership`. A group is made on the daemon asked, and every
other verb is done by the daemon that keeps the group. `group_new` takes its members with it,
because Zeno joins no group and one with nobody in it would have no reader. `group_set` changes
only the fields it is given, merged where the group is kept, so it cannot undo a change another
machine made to the others. A refusal has changed nothing, and `message` says why in a sentence.

`zeno.msg.open` and `zeno.msg.close` are workspace verbs (4.7), so the workstation carries them out
whichever daemon is asked, and a group named on another machine is the same group there. They take no
guards and cannot be batched. Opening needs no operation, since a group has one conversation pane and
a second call finds the first one's. A pane is made on the workstation itself, where the person's
groups are read. One that is already open on a linked machine is brought forward or closed there.

`zeno.forward.add`, `remove` and `open` act on the daemon that holds the SSH links, which is the
workstation's, and never cross a link. Any other daemon refuses them `unsupported`, and the API
refuses them from another machine's daemon, so nothing on an SSH machine can open a port on the
workstation through them. They take `operation`, `await` and `give_up_after` and no guards. None
requires an operation, since a repeated `add` of a fixed `listen` or a repeated `open` finds the
first one's forward; an `add` with `listen = 0` makes another each time unless an operation names
it. An unknown machine or forward is refused `invalid`, and a machine whose SSH link is down, or a
forward still reconnecting, ends `gave_up` with `unreachable`. `open` asks the daemon that runs the pane which ports its processes
listen on. It is refused `cannot` when there is none or not the one named, and `invalid` when there
are several and `port` names none. Its forward belongs to the pane, and a window removes it once the
pane has closed. `zeno.forward.list(machine)` is a read, which returns nil and `unsupported` where
the verbs are refused.

`zeno.retry` is gone, and with it the re-delivery of an ending that was already heard.

A restart or a handoff loses nothing the runtime needs: each use's binding is in the plugin's
store, with its try's number, its deadline and whether it was sent or has ended (4.4, rule 1). A
plugin's watches run again at load and call the same verbs under the same operations. A try that
had not ended is still in flight: the runtime resends it under its number to the daemon it was
bound to, or only its cancel if the plugin had cancelled it, and the record kept there answers. A
try whose ending was written is not told again. A plugin keeps no flag for what it has in flight and
resets nothing on `daemon.started`.

### 5.5 Watches

A watch is a function the runtime calls whenever something it reads may have changed. It replaces
the `judge_all` function, the `pending` table, the retry timer and the `due_ms` bookkeeping that
each built-in plugin writes by hand today.

    local watch = zeno.watch_panes(kinds, filter, fn)   -- fn(pane), once for each pane concerned
    local watch = zeno.watch(kinds, fn)                 -- fn(), once

`filter` is `zeno.panes`' filter, and the watch runs only for panes it matches. `kinds` are
heard about those panes on any machine the filter admits, and about the groups this daemon keeps
or mirrors. The runtime runs a `watch_panes` watch for a pane:

1. when the plugin loads, when the pane opens or reopens, and when the pane starts to match the
   filter;
2. when an event of one of `kinds` is about the pane;
3. when an event of one of `kinds` is about a group, for each member of that group the filter
   matches, and when one is about neither a pane nor a group, for every pane the filter matches;
4. after `resync`, `config.changed` and `daemon.started`, and when a linked machine becomes
   `current`, for every pane the filter matches;
5. when an intent the watch submitted for the pane ends, and again at that intent's `retry_at_ms`
   if it has one;
6. when the watch asked for it with `zeno.again` or `watch:run`.

A `zeno.watch` watch has no pane. It runs when the plugin loads, on every event of its `kinds`,
after the four events of 4, when an intent it submitted ends or comes due, and when asked.

Whatever happens in one batch (5.2) runs a watch once for each pane, after the batch's listeners.
Runs go in the order of the panes' ids, so two daemons given the same events run the same calls.

`zeno.again`, called inside a watch, asks for one more run for the same pane:

| Call | Runs again |
|---|---|
| `zeno.again{ at_ms = t }`, `zeno.again{ after = "30s" }` | then. Several calls keep the earliest |
| `zeno.again{ pane = other }` | when anything in that other pane's record changes but its two quiet fields (5.2), when it opens or closes, and when its machine's link changes. The watch's `kinds` and filter do not narrow this, and the other pane may be on any machine |
| `zeno.again{ panes = filter }` | when a pane that matches the filter changes in that way, and when a pane starts or stops matching it |

Each run starts with nothing asked, so a watch that no longer needs a later look does not ask for
one. A run may ask for one time, up to 16 other panes and up to 4 filters. `watch:run(pane)`,
called from anywhere, asks for a run once the current handler returns: a plugin calls it after
changing something a watch reads that no event announces, such as its own store.

When a pane stops matching the filter or closes, the watch stops running for it and what it asked
with `zeno.again` is dropped. Intents it has in flight are left to end.

A watch is written as a function of what is true now: read the pane, decide what should happen,
call the verb for it under an operation that names the episode, and cancel or forget the
operation when it should no longer happen. The runtime's rules in 5.4 turn repeated calls into one
submission, a paced retry or nothing. Section 8 has three plugins written this way.

### 5.6 Timers

| Call | Answers | Kept across a reload or restart |
|---|---|---|
| `zeno.after(duration, fn)` | a timer with `:cancel()` | no |
| `zeno.at(at_ms, fn)` | a timer with `:cancel()` | no |
| `zeno.every(duration, fn)` | a timer with `:cancel()` | no |
| `zeno.schedule{ key, after = \| at_ms = , pane, data }` | | yes |
| `zeno.unschedule(key)`, `zeno.scheduled()` | | |

`zeno.at` is new. `zeno.every` returns a timer like the other two, where today it returns a
bare number for the timer-cancelling `zeno.cancel(id)`, which is gone: `zeno.cancel` now takes
an operation (4.4).
A durable timer fires as a `timer` event with `key`, `data`, `late_ms` and `attempt`, and `pane`
when it names one. A timer for a closed pane waits for its reopening and is dropped when the pane
is forgotten, as today.

### 5.7 Store and settings

`zeno.store` and `pane:store()` have the calls `get`, `set`, `update`, `delete` and `keys`. All of a
plugin's code shares one store. `update(key, fn)`, since Lua API 0.14, stores what `fn` makes of the
value and lets nothing else write between the read and the write; `fn` may not call Zeno. A pane's
store goes with the pane through a close and a reopen and is dropped when the pane is forgotten.

`zeno.config` is the plugin's root settings and `pane:config()` the settings that apply to that
pane. A local pane's own settings come first, then the longest matching directory, its harness,
and the root. For a linked pane the observing daemon applies its own directory, harness, and
root settings using the placement in the published pane record. Within a batch, the same
settings govern enablement and `pane:config()` (Fencil: `linked-pane-plugin-settings`).

### 5.8 Publishing

| Call | Publishes |
|---|---|
| `zeno.set_record(namespace, key, value, { durable = })`, `pane:set_record(...)` | a record (3.6) |
| `zeno.delete_record(namespace, key)`, `pane:delete_record(...)` | its removal |
| `zeno.emit(namespace, name, value)`, `pane:emit(...)` | an event, to other plugins and to the API. `pane:emit` says which pane it is about |
| `pane:decorate(key, { kind = , text = , tone = , color = , progress_percent = })`, `pane:undecorate(key)` | a decoration on a pane this daemon runs |
| `pane:tag(name)`, `pane:untag(name)` | a tag on a pane this daemon runs, for a pane filter's `tag` (5.3) |

`durable` replaces `persist`. A decoration is given as the record a reader gets, with `kind` one
of `badge`, `subtitle` or `status`, where today the kind is the name of the key that holds the
text. Since Lua API 0.3 a decoration may name its own `color`: one of the terminal's six hues by
name (`red`, `green`, `yellow`, `blue`, `magenta`, `cyan`), kept as the name so a theme change
recolors it, or `#rrggbb`. The shell draws that color in place of the `tone`, moved toward the
text color until it reads on the row it is drawn on, and the decoration keeps its `tone` for a
reader that draws no color.

A tag, since Lua API 0.12, is a name a plugin gives a pane and Zeno never draws. An action whose
`when` asks for it appears on the tagged panes alone, so a plugin decides in its handlers which panes
an action is for. Any plugin's filter matches it, and only the plugin that set it can take it off.
A tag is not kept through a daemon restart or an upgrade, and goes when its plugin unloads, so a
plugin sets its tags again as it loads.

### 5.9 Asking the person

A plugin can ask the person in a conversation with `zeno.post` or prompt them in the window
that ran an action with `ui.pick`, `ui.input` or `ui.confirm`.

**`zeno.post{ to = "@human", track_reply = true, ... }`** tracks the person's answer to a post.
Tracking defaults to false and requires `@human` as the sole recipient. A post takes the fields,
guards and operation rules of section 4 and returns an intent. Omitting `operation` gives a new
ID each time. `about` names the pane the post concerns, which the banner leads to and whose state
its guards read. A named conversation takes precedence when routing the post.
The conversation is the `group` when one is given, otherwise the one `between` names, otherwise the
one between the person and the `about` pane, chosen as 4.2 says, as today. `between`, here and in
any post, may name a pane that has closed, on this machine or a linked one, for as long as its
daemon has not forgotten it. That is how a notice about a closed parent's helpers reaches the
parent's conversation.

The state of the `about` pane alone does not delay the post. An intent can wait for
another daemon to check its pane or to store the post in its conversation. The pending
intent appears in `zeno plugin status` until it ends. If a hop to the home would discard tracking
metadata, the post is refused before it is written, with `peer_too_old`.

When the person answers, the plugin hears `msg.answered` with `operation`, `pane` and the
`data` the post carried, and either `answer`, the option picked, or `reply`, the text
typed. How the answer finds the plugin:

- The group's home keeps, in the entry of the post itself, the plugin that published it (its identity,
  5.1, and the daemon it runs on), the operation and the `data`. So the data lasts as long as the
  question does, whatever the runtime has forgotten and however the plugin has named its operations
  since.
- An answer is the entry that answers that question. The home refuses, as `not_asked_of`, one an
  agent posts as `@human`, which its pane marks. The home sends an answer to the plugin's daemon with
  what it kept. The event names the `group` and carries `question` and `entry`, the numbers of the
  two entries.
- Delivery is at least once. The runtime marks an answer by its home, group and entry after all
  matching listeners succeed. It asks the home for unmarked answers on reload, restart and reconnect.
- An answer waits while the publishing plugin is absent, turned off or has no listener. It is
  dropped when the pane is forgotten or the home drops the record. A plugin with a different
  identity (5.1) cannot receive it.

**`ui.pick{ title, options, multiple }`**, **`ui.input{ title, placeholder }`** and, since Lua API 0.12,
**`ui.confirm{ title, body, confirm, tone, type_to_confirm }`** ask the person something now and
return the answer, or nil when they dismiss it. A confirm's answer is `true`. They work inside an action or command
handler whose `ctx.interactive` is true, which is when a person started it from a window: the omni
bar, a key or a menu. Anywhere else they raise an error.

- The handler is suspended while the prompt is up. Other handlers of the plugin run meanwhile, and
  the wait counts against no time limit. A plugin may have 8 handlers suspended at once. When the
  handler resumes, its reads see the present, and a record it read before the prompt is as it was
  then. So it reads the pane again before acting on it, and gets nil if the pane closed meanwhile.
- The window that started the action shows the prompt. For a pane on another machine, the window
  sends the action to that machine's daemon itself, so the prompt and its answer travel on the
  window's own connection to it. An action carried from one daemon to another has no window to
  ask, and asking raises in its handler.
- An option of a pick is a string, or, since Lua API 0.12, a table: `id`, `label` (the id unless
  given), `detail` shown beside the label, the `section` it is listed under, and `selected`. A string
  is an option with only an `id`. What is typed narrows the list by label and detail. Sections keep
  the order they are first named in, and options with none come before them. A pick holds at most
  256 options, whose ids differ.
- A pick returns the id of the one picked, and starts on the option marked `selected`. Marking two is
  an error. With `multiple = true` the options have checkboxes, those marked `selected` start ticked,
  and the pick returns a list of the ids ticked, in the order the options were given. The list is
  empty when the person accepts with nothing ticked, which dismissing is not: that is nil. Tab or a
  click ticks an option, narrowing the list unticks nothing, and Return accepts.
- A confirm shows `body.markdown` under its title and two buttons, Cancel and the one named by
  `confirm`. `tone` takes an overlay card's names and defaults to `neutral`. With
  `type_to_confirm`, the button stays off until the person has typed that text exactly, and the
  daemon compares it again before the handler gets `true`. Return presses the button, except for
  `tone = "error"` without `type_to_confirm`: that one takes a click or Command-Return, so that a
  Return meant for the terminal as the question opens confirms nothing.
- A window from before a kind of question existed cannot show it. The daemon refuses the action,
  asking the person to update Zeno, and the handler is answered nil.
- The prompt has no time limit. Dismissing it, closing the window or losing the link answers nil.
  After its window has closed or its link is lost, a handler that asks again gets an error, as
  it does wherever nobody can be asked. A reload of the plugin ends the handler. The question stays
  up until it is answered, and then says that the plugin never got the answer. What was typed into
  an input can be copied.

**A pane's type asks with the same three calls**, since Lua API 0.14, in a load, a task or a method
(`docs/pane-types.md`, section 4.3). No window ran those, so the question goes to the window that shows
the pane, on the Mac attached to the pane's daemon:

- When no window shows the pane, the call fails at once with "no window can ask the person here". That
  is so for a pane in a hidden tab, for a Quick Terminal that is hidden, and for a window from before
  daemon protocol 1.32.
- A pane whose tab is not in front has its question held until that tab comes forward. Once up, the
  question stays up through a tab switch. Two questions of one pane are shown one after the other.
- The question takes the keyboard only when its pane has it. Otherwise it is drawn without the
  keyboard, and a click gives it the keyboard.
- The pane reads `blocked` until the question ends, and `zeno window` says why: "<type> asks: <title>".
  That changes only what people and agents are told. An agent in the pane keeps its own state, so its
  messages still ring it and it can still be compacted.
- Zeno takes the question down when the pane closes, the type stops or restarts, the wait is canceled,
  or a new daemon takes over. Text already typed into an input can be copied.

### 5.10 Defaults for new groups

`zeno.group_defaults{ default = {...}, named = { <group> = {...} } }` declares the policy a new
group starts with. Each policy takes the fields of 3.4: `delivery`, `may_override`, `ring`, `allow`
and `membership`, with `paused` for a group that starts paused.

- The daemon's own fallback and the built-in `conversation` plugin's declaration are one value, so
  a group made before any plugin has loaded starts as one made after.
- Declarations from several plugins merge field by field, a later layer's field replacing an
  earlier one's, and within one layer the plugin later in name order replacing the earlier. A field
  given as an empty list replaces, and a field left out does not.
- A named group starts with the merged `default`, with the fields of its merged named rule laid
  over it. So a rule that gives only `delivery` keeps the default's `may_override`.
- A plugin may call it at load and from a `config.changed` listener, and its last call replaces
  its earlier one. So a changed setting reaches the next group without a reload.
- An explicit `zeno msg group new --policy` wins over every declaration, and the group is made
  with its policy in one log entry.
- The `conversation` plugin reads its defaults from `[plugins.conversation]`, so a person changes
  a default in `config.toml` without writing Lua.

A group keeps the policy it was made with, as today.

### 5.11 Actions and commands

`zeno.action(name, spec, fn)` and `zeno.command(name, spec)` register, from `init.lua` only,
as today. A command's spec holds its typed arguments and flags, its `run` handler and its
`subcommands`, each with a `run` of its own. A spec with `interactive = true` says the handler
asks the person (5.9). Either kind of handler may call a verb with
`await = true` and be suspended until it ends (5.4).

A command's flag with `repeatable = true` may be given more than once, and its last positional
argument with `variadic = true` takes every word left. Everything after `--` is that argument's,
even when an earlier one was left out. The handler gets a list for either, empty when nothing was
given.

A command with a `--pane` flag runs on the daemon that owns the pane named, and one without runs
on the daemon asked. A command with `target = "caller"`, or with a repeatable `--pane`, runs on
the daemon that owns the pane it is called from, whatever panes it names. Called from outside any
pane, it runs on the daemon asked. It reads the panes it names as they were typed, and
`zeno.pane` finds each, on a linked machine too. A daemon asked to run one for a caller whose
pane it does not own refuses it, and says to send the command to the daemon that does. That
happens to a program on the API, since the CLI in a pane asks that pane's own daemon.

A handler's `ctx` has `args`, `pane` (the record of the pane acted on), `caller_pane` (the record
of the pane the caller sits in, when it has one), `interactive`, and `caller`: `omni`, `key`, `cli`,
`api`, `plugin` or `canvas`. A `canvas` caller is an HTML canvas's page calling
`window.zeno.action`: `caller_pane` is the canvas, `interactive` is true, a `core.` action is
refused and its arguments are at most 64 KiB. A command's `ctx` has `flags`, `json` and `cwd` as
well. A handler returns nil, a string, or a table of `text`, `stderr`, `json` and `exit`. `caller_pane` is new, and an action
carried to another machine now arrives with its `caller`, `caller_pane`, `interactive` and the
window that started it, where today it arrives as `api` with none of them.

An action's id is `<plugin>.<name>`. A core action's is `core.<binding>`. One catalog holds both,
and the omni bar, a keybinding, `zeno action run`, and the API's `plugin.list_actions` and
`plugin.run_action` all read it. Each entry says whether it takes a pane and whether it
`needs_window`. An interactive plugin action does: asked for by anything but a person at a window,
it is refused `needs_window`. So do the core actions that run through a window's own menus, which
are refused that way where no window can run them.

An action's spec can declare `menus = { "omni", "pane", "agent_row", "tab" }` using any subset
of those names. Omit `menus` for an omni bar item. An empty list places the action in no menu.
The complete action catalog stays available to keybindings, the CLI, and the API. Matching
right-click items appear below the built-in items, after a divider.

`when` takes a pane filter (5.3), which the window holds against state it already has: `state` is
the state it shows, including `done`, and `daemon` takes the window's name for a machine.
A pane or agent-row menu tests its clicked pane. A tab menu tests each daemon holding part of the
tab, so only `daemon`, `owned` and the tab's `hidden` flag can match there. A window from before a
field existed cannot test it, so the daemon leaves the action out of that window's menus. A tab
action receives the clicked tab as `ctx.tab` and the daemon that holds that part as `ctx.daemon`.
An action that requires a pane is omitted from tab menus.

An action whose `when` has `selection = true` is given the text selected in its pane as
`ctx.selection`, when it is run from the pane's menu, its agent row, the omni bar or a key. No other
action is told that anything is selected. A key runs the action with nothing selected too, and
`ctx.selection` is then nil, as it is for the CLI and the API. The window refuses the run when more
than 256 KiB is selected, rather than cut it. The run log never holds the text, so an error the
handler raises is logged and shown as "The action on the selected text failed."

`run_on = "pane"` is the default and uses the target daemon's catalog. In the omni bar it tests the
focused pane when that pane belongs to the target daemon. `run_on = "workstation"` uses the
workstation's catalog for keybindings, the omni bar and context menus. Menu predicates still test
the focused or clicked target, including on a linked daemon. The workstation action receives
`ctx.window`, the chosen tab as `ctx.tab` and, when the invocation has a pane, `ctx.pane` and its
`ctx.daemon`. It uses the workstation's store and runs its commands there. If the workstation
cannot run the action, the window reports it unavailable.

### 5.12 Values

A value that crosses between Lua and JSON, in the store, a record, an event, `data` or a setting,
converts by these rules:

- A JSON array becomes a Lua table that remembers it is an array, and goes back as an array, empty
  or not. `zeno.array{}` makes one.
- A Lua table with only the keys 1 to n is an array. An empty plain table is an object.
- JSON `null` as an object's field is read as nil, and a field set to nil is left out. Inside an
  array `null` is read as `zeno.null`, so the array keeps its length. Writing `zeno.null`
  anywhere writes `null`.
- A whole number stays an integer both ways, across the full signed 64-bit range. A float with no
  fractional part is written as a float.
- A table with mixed keys, a hole, a key that is neither a string nor an index, a NaN or an
  infinity is an error.

`zeno.json.encode(value)` and `zeno.json.decode(text)` (Lua API 0.9) apply the same rules to JSON
text, so a plugin can read a command's `--json` output from `zeno.exec` or hand structured state
to an HTML canvas. `encode` writes object keys in sorted order and raises on a value the rules
refuse. `decode` returns nil and a reason, with a line and column, for text that is not JSON. A
document that is only `null` decodes to `zeno.null`, so nil from `decode` always means failure.
A number with a fraction or an exponent, or outside the signed 64-bit range, decodes as a float.
Text nested more than 128 deep is refused as not JSON, and `decode` raises when what the text
holds passes the plugin's memory limit.

### 5.13 Limits and errors

Two limits are defaults a person can change under `[lua]` in `config.toml`: 16 MiB of memory for
each plugin (`memory_mib`) and 10 million instructions for each handler (`handler_instructions`).
The rest are fixed and are part of the contract: 250 ms of CPU time for each handler and 2 s for
a load, 1 s of CPU time for one call of an action or a command across its start and every resume
after a question, an awaited intent or an exec, 256 listeners and
watches together, 1024 timers, 64 actions and 32 commands; a record of 16 KiB, 256 records and
256 KiB of them for each plugin; 4 decorations on a pane from one plugin and 12 in all; 8 tags
of up to 64 bytes on a pane from one plugin and 32 in all; a store of 256 KiB; and the remembered operations of 4.4.

Intents: 256 in flight for each plugin, counted once by the plugin's own daemon, those carried to
another machine included, as today, and a daemon carrying out another daemon's verb counts nothing
for it; 20 a second with bursts of 40; and 4 a minute of compact, clear and type
together for each plugin and pane. `send` counts toward the first two and not the last, since
answering a menu takes several. Plugins do not share that last limit. What bounds them together
is the queue's own rule of one compaction and one line for a pane (4.3). A call past a limit
returns an intent that ends `refused` with `queue_full` or `rate_limited`. Today one of those
returns `nil` and the other returns an id.

A handler that raises an error, or passes a limit, is counted against that handler, and the
circuit breaker turns the handler off after 5 failures in a row or 10 in ten minutes, until the
plugin reloads, as today. A watch is one handler.

### 5.14 The reference

One table in `crates/zeno-lua` lists every function, every field of every record and event, and
every option of every verb, each with the version it came in. `zeno docs plugins` prints its
reference from that table, and four tests hold it:

- every name the runtime registers is in the table, and every name in the table is registered;
- every pane, group, entry and post field in the table is a field of the API's schema, apart from
  those the table marks as Lua's own (`owned` and the methods), which holds 3.2's claim that a Lua
  record is the API's;
- the table still reads the copy of itself the last release shipped, unless the Lua API's version
  was raised;
- the three plugins of section 8 load against the table's names and pass their tests:
  `compaction` and `helpers` as the built-ins they are, and `budget` as a fixture.

### 5.15 Processes and local files

`zeno.exec(argv, opts?)` passes an argument vector to a program on the plugin's daemon.
An action or command may await its result. A handler that cannot suspend supplies an `on_exit`
callback. Prompts, awaited intents and execs share the limit of eight suspended handlers. The
daemon limits a process's time and output and how many run at once, and a program past that number
waits its turn. Reload, disable, unload and handoff terminate active process groups and end their
waiting calls. Exec results apply only to the plugin load that submitted them.

The daemon reports each plugin's handler and CPU counts, sampled Lua memory peak, exec counts and
duration, and intent calls and refusals through `zeno plugin status`. A slow step exceeds
`slow_handler_ms`, which defaults to 25 ms of thread CPU time. The daemon keeps the ten latest
handler errors and their available tracebacks in the current load's memory. A code reload, restart
or handoff starts the measurements over. The run log records slow handlers and exec starts,
endings and timeouts. Arguments, process output and status tracebacks stay out of those records.

`zeno.spawn(argv, opts?)` starts a program using the daemon's login-shell environment. Its
reader filters lines before Lua, coalesces matching output, and counts lines dropped to bound
memory. A batch reports its stream and whether any delivered line was truncated. The reader
finishes output before calling `on_exit`. `[plugins].max_spawns` sets the per-plugin admission
limit, separate from exec's slots. A stop, unload, global runtime-limit change or handoff
terminates the group and suppresses later callbacks. If a handoff fails, the old daemon calls
the stopped spawns' exit handlers with `reason = "handoff"` when it resumes. An ordinary settings
edit preserves active spawns and PID watches when the plugin code stays the same.

`zeno.proc.watch_pid(pid, opts)` records the OS process start time as Unix nanoseconds and
watches for exit. The daemon checks an optional `expected_start_time_ns` and reports `gone` or
`pid_reused` immediately to the callback. The handle can stop the watch without affecting the
process. The daemon uses native exit notifications on macOS and Linux, with a start-time check
on each fallback probe when Linux lacks pidfds. After a refused handoff, the old daemon resumes
the PID watches it held and delivers any exits that arrived while it was quiesced.

`zeno.fs.read`, `zeno.fs.write` and `zeno.fs.stat` operate on that daemon's files and expand
a leading `~/`. A read or write is capped at 4 MiB. Write replaces a regular file atomically by
default and can append or create missing parent directories when asked. The host supplies
process and file fixtures to the offline runtime. See section 7.1 of `docs/lua-plugins.md`
for options and result fields.

### 5.16 Terminal link rules

`zeno.link_rule(spec)` registers a rule during plugin load. The ID must match
`[a-z0-9_-]+` and be unique within the plugin. Supply an Oniguruma `pattern` and exactly one
of `url` or `action`. `action` names a handler the same plugin registers with `zeno.action`.
Pass either the registered name or its qualified `plugin.name` ID. Zeno resolves the
reference when initialization finishes. `priority` is an integer and defaults to 100.

The workstation daemon gathers rules from package plugins, local plugins, and the user's
`init.lua`. A daemon reached over SSH refuses these declarations at load. The window orders
plugin rules by ascending priority, then layer (package, local, user), plugin name, and rule ID.
OSC 8 hyperlinks are first, followed by `[[links]]` in declaration order, the ordered plugin
rules, and the default URL matcher. The combined custom list is capped at 64.

The config and Lua loaders validate the pattern length and template syntax.
`zeno plugin check` uses the same Lua load checks. libghostty compiles the patterns as one
list. A refused registration names the config declaration or the plugin and rule ID. The
renderer keeps the last successful list, including the template paired with each rule index.

Hover passes the winning rule's original match and capture bytes to the core in the app process.
The core expands `preview`, or `url` when there is no preview. An action rule without a preview
has no banner text. The pane draws bounded plain text at the bottom left. Finding the match and
drawing the first card make no daemon request.

Since Lua API 0.11, `preview` can also be a function, or a table with the function in `load`. Once
the pointer has rested on the match, the window asks the workstation daemon to run it
(`LoadLinkPreview`, protocol 1.29) and draws the card it returns, if the pointer is still there.
The daemon ends a run after 8 seconds, with any subprocess it waits on. The function runs with no
click, so the match is untrusted input that no person chose to act on. Its fields, cache and
failure behavior are in section 19 of `docs/lua-plugins.md`. An app that speaks protocol 1.28 or
older draws the rule's `overlay` card and loads nothing.

Cmd-click expands the full URL and applies the terminal hyperlink policy, including SSH loopback
forwarding through the clicked pane. `open_urls` can block a custom URL click. The window says so
when it does. If expansion fails because of its size limit or an invalid raw capture, the click
has no effect because there is no safe destination. A rule list replacement invalidates a click
based on the previous hover.

An action rule runs the registered handler on the workstation daemon. The handler sees
`ctx.caller == "link"`, the clicked terminal as `ctx.pane`, and that terminal's daemon ID as
`ctx.daemon`, including for terminals on SSH machines. If the workstation has yet to receive the
pane's record, `ctx.pane.pane` still gives its ID. The handler may ask the person over the window
they clicked. Its arguments come from the click, with `ctx.args.match` holding the whole match and
`ctx.args.captures` indexed from 1. A capture group that did not match reads as `nil`. A group
that matched an empty string reads as `""`. The encoded arguments are limited to 64 KiB.

The match and captures are untrusted terminal bytes. Validate them before using them in paths
or markup. Pass validated values as individual arguments in `zeno.exec`'s argv array. Keep
terminal text out of shell strings.

## 6. The API for programs

### 6.1 Requests

| Request | Since | Changes |
|---|---|---|
| `api.subscribe`, `api.read_pane` | today | |
| `api.operation` | new | takes `operation` and reads how it stands without submitting anything: `none`, `queued`, `started`, `done`, `unknown`, or the ending it is remembered with (4.4). It is asked of the daemon the verb was sent to, and its answer has two parts. `ending` is what the caller was told of the last try, from the binding, and is absent while that try is in flight. `record` is what the daemon that acts holds for the use, with its try number, and is absent when that daemon cannot be asked. A caller that missed an ending, or was told `unknown` with `no_answer`, reads how the work really stands from `record`. The read begins no try. When it finds the ending of the try in flight, the daemon that was asked takes that ending as rule 4 of 4.4 takes any, so `ending` and a later repeat cannot disagree |
| `api.cancel` | new | takes `operation`, and is asked of the same daemon (4.4) |
| `pane.new`, `pane.reopen`, `pane.new_canvas`, `pane.write_canvas`, `pane.read_canvas`, `pane.restart`, `pane.send` | today | `pane.new` takes `env` and workspace placement (`tab`, `window`, `split`, `floating`, `scope`, `rect`, `minimized`) |
| `pane.reopenable` | new | takes nothing and lists the closed panes a reopen can still bring back, here and on linked machines |
| `pane.adopt` | new | the verb adopt. Takes `pane` or `helpers_of`, `parent`, `operation`, `expect`, `unless` and `give_up_after_ms`, and is answered with the helpers that changed parent when it ends |
| `pane.rename`, `pane.color`, `pane.set_quiet`, `pane.set_seen`, `pane.set_hidden` | new | the verbs rename, color, quiet, mark_seen and mark_unread, and hide and show. Each takes `operation`, `expect`, `unless` and `give_up_after_ms`, and is answered when it ends |
| `pane.restart_type` | new | the verb restart_type. Takes `pane`, `start_over`, `operation`, `expect`, `unless` and `give_up_after_ms`, and is answered when it ends |
| `pane.describe`, `pane.get`, `pane.next_event` | 0.18 | read what a pane's type declares, its fields with the pane's `revision`, and the first thing that happened after a revision, waiting `wait_ms` for one. They are no verbs and record nothing |
| `pane.items` | 0.18 | reads the items that a list in a pane of rows holds after its filter. Takes `pane`, `list`, `from` and `limit`. It is no verb and records nothing |
| `pane.call` | 0.18 | the verb call. Takes `pane`, `method`, `args`, `caller_pane`, `wait_ms`, `operation`, `expect`, `unless` and `give_up_after_ms`, and is answered when the method ends or `wait_ms` is over |
| `pane.compact`, `pane.clear` | today | take `operation`, `expect`, `unless`, `give_up_after_ms` (section 4). `Guards` is rewritten to match 4.3 |
| `pane.type` | new | `pane.type_when_ready` under the name the verb has, with the same fields |
| `pane.close` | today | takes `operation`, `expect`, `unless`, `with_parent`, `after_turn` |
| `msg.history`, `msg.ack` | today | |
| `msg.post` | today | `delivery` replaces `urgent` and `when_idle`; `options` replaces `answers`; takes `between`, `about`, `expect`, `unless`, `give_up_after_ms` |
| `msg.ring` | new | `msg.wake_again` under the verb's name, without its guard (4.3) |
| `msg.group_new`, `msg.group_set`, `msg.group_add`, `msg.group_remove`, `msg.group_delete`, `msg.pause`, `msg.resume` | new | the group verbs, as the human or the participant in `as`; `fields` names the parts of `policy` to take |
| `forward.add`, `forward.list`, `forward.remove`, `forward.open` | 0.15 | the forward verbs and the read of 5.4. The three verbs take `operation`, and are answered when they end |
| `plugin.run_action` | today | `pane` is the pane acted on and `caller_pane` the caller's; an unknown action is refused `NO_ACTION`, and one that needs a window `NEEDS_WINDOW` |
| `plugin.list_actions` | new | the catalog of 5.11: each action's id, title, arguments, whether it takes a pane and whether it needs a window |
| `plugin.run_command` | today | `pane` and `caller_pane` as for `run_action` |
| `workspace.get` | 0.11 | reads the local workstation's workspace |
| `workspace.change` | 0.11 | takes one typed workspace verb from 4.7 and its guards, and answers when it ends |

In a schema, `expect` is a message with one `optional` field for each field of 4.3 and a list,
`absent`, of the fields expected absent.

Section 4's `operation` is taken by the requests of the first six verbs, the five requests
that set something about a pane, and the workspace verbs. An action or a command takes none. The verbs
its handler calls carry their own, and a program that lost an action's answer has no way to ask for
it again. The requests marked today that already carry a
request id of their own, `pane.new` among them, keep it, and `api.operation` and `api.cancel` know
nothing of those ids.

A queued verb, which is compact, clear or type, is answered as soon as it is queued or refused,
and the answer carries `standing` and the `submission` number its ending will carry:

| Answer | `standing` | Means |
|---|---|---|
| DONE | `queued` | taken up now |
| ALREADY_SO | `queued` or `started` | a repeat of work still in flight |
| ALREADY_SO | `done` | a repeat of work that happened |
| UNKNOWN | `unknown` | 4.5 |
| REFUSED | | not taken up, or a repeat of work remembered with another ending, which the answer carries |

How a queued verb ends later is an event (6.2), and a client that missed the event asks
`api.operation`. Close, post, ring and the five requests that set something about a pane are
answered when they end. `pane.compact` and `pane.clear`
asked without an `operation` behave as today.

Gone from the schema: `pane.type_when_ready`, `pane.close_orphan`, `msg.wake_again`,
`msg.tell_person`, and the messages `Submission`, `IntentOutcome`, `IntentStep`, `TellPerson` and
`TellPerson.HoldingGuard`. A program that wants to tell the person something posts to `@human`.

### 6.2 Topics and events

The topics are unchanged. What is new:

- **`IntentEnded`**, on `TOPIC_PANES`: a queued verb on a pane ended. It carries `pane`, `verb`,
  `operation`, `submission`, `client` (who asked: a program's name or a plugin's), `outcome`,
  `reason`, `guard` and `step`, in section 4's words. Every subscriber to the topic sees it,
  whoever asked.
- **`PluginRecordRemoved`** gains `source`, `pane` and `at_ms`, and `PluginEvent` gains `source`
  and `pane` (3.6).

`Pane` changes as 3.2 says. A change to `last_input_at_ms` alone publishes no event.

`TOPIC_WORKSPACE` and `workspace.get` expose the workstation's workspace only on the local daemon.
A subscriber receives a whole `WorkspaceSnapshot` and then whole `workspace_changed` updates.
Within one connection, the higher `workspace_rev` is newer. A new connection's snapshot replaces
what the subscriber had. Workspace writes forwarded from a peer do not confer ownership.

### 6.3 `Features`

`Features` is how a client learns what an older daemon lacks without being refused. Its rule
becomes one a test can check:

- every request is in `requests` and every topic in `topics`;
- every field of a request that came in a later minor than the request is in `options`, as
  `<request>.<field>`;
- every field of an answer or event that came in a later minor than its message is covered by an
  entry in `fields`. One entry may cover several fields that arrive together.

`proto/zeno_api.features.toml` lists each such field with the minor it came in and the entry that
covers it. A field needs its line for as long as its minor is above the oldest minor served: below
that, every client served already has the field. A copy of the file as the last release shipped is
kept beside the schema's baseline. A test fails when:

- a field is in the schema, missing from the baseline's copy of its message and missing from the
  file, unless this minor is itself the oldest served;
- a line of the last release's copy whose minor is still above the oldest served is missing from the
  file, so a line cannot be dropped once the baseline holds its field;
- the file names a field the schema lacks, or an entry a running daemon's `Welcome` does not
  advertise;
- a line's minor is at or below the oldest minor served, since that line should go.

Today the rule has exceptions a reader must judge ("self-describing when present"), and nothing
checks it.

A field whose unset value means something, such as a `delivery` left to the group, is `optional`
or an enum with an unspecified zero, so a client can always tell unset from a default.

### 6.4 A client's name

`Client.name` scopes a client's operations, so two programs with one name share them. The name is
1 to 64 characters of lowercase letters, digits, `-`, `_` and `.`, starting with a letter, and a
`Hello` without a valid one is refused when it first sends a request that takes an operation. A
program that runs as several instances at once gives each a name of its own, such as
`lookout.laptop`. The schema's header says so where it explains operation ids.

### 6.5 What daemons say to each other

A daemon carries a verb to another daemon as the same request a program would send, inside an
envelope that adds what only a daemon may say: which plugin on which daemon asked, who called an
action and from which window, where to send the ending, and for a verb the use's id, the try's
number, its deadline and the time it has left (4.4). The request inside the envelope leaves out the
public `operation` field, since the name stays with the daemon that was asked. A cancel is a message
of its own with the same id, number and deadline, and an ending sent back carries the id and the
number. The envelope, the ending sent back and anything else only a daemon sends are defined in
`proto/zeno_daemon.proto` and are no part of this contract.

Linked daemons can be different builds (4.6), so:

- The envelope is versioned with the daemon protocol. A daemon sends it only to a daemon whose
  protocol minor has it, and refuses the verb `peer_too_old` otherwise. It also carries what only a
  plugin may say, which no public request has: a holding to expect (4.3).
- The feed of panes and of shared groups between daemons moves under the daemon protocol's version
  rule. Today it is an API subscription opened inside the link, so it answers to the API's. It still
  carries the API's `Pane`, group and entry messages. The API's own wire check lets a break through
  when the oldest minor served moves, so the messages the feed carries get a check of their own:
  each stays wire-compatible with every daemon protocol minor this daemon still links to, whatever
  the API's minors do. A breaking API minor on one daemon then costs the link nothing.
- A field of those messages, or of the daemon protocol, that changes its shape or its meaning gets a
  new number. `pending_compaction`, one enum value, is retired, and `pending`, a list, is a new
  field. Tag 20 is reserved, so a daemon protocol reader that only knows `pending_compaction`
  sees no queued compaction. `state_since_ms`, which dates another state than `since_ms` did, is
  a new field too. A field that only changes its name keeps its number.
- A daemon built before pane types, protocol 1.32, cannot say which of its panes are not terminals,
  and no second way to read it is kept, since Zeno is before version one. Its machine is shown as
  `too_old`: none of its panes or groups cross the link in either direction, and no verb is sent to
  it, until a newer app takes its panes over, which replaces it. Messages still cross the link.
- The tests for a change to any of this run an older and a newer daemon against each other in both
  directions, an adopted daemon included: panes and shared groups appear on both sides across a
  breaking API minor, and a guarded close that the older daemon cannot check is refused and closes
  nothing.

`zeno_api.proto` then holds only what a program is promised, and a test fails if a message in it
is reachable from no request, answer or event.

## 7. `zeno events --json` and `zeno window --json`

`zeno events --json` prints one JSON object a line: a snapshot, then each event, then `ended` if
the daemon ends the subscription. Its promise is the API's. It subscribes to panes, machines (for
`machine_link_changed`; static `machine_changed` updates are omitted), and plugins.

Each line is an envelope the CLI writes around messages printed by reflection. The envelope is
today's:

| Line | Keys |
|---|---|
| snapshot | `type` (`snapshot`), `api`, `daemon_api`, `epoch`, `through`, `sources`, `panes`, `machine_links` when the subscription includes machines, and `plugin_records` when it includes plugins, both of which `zeno events --json` always asks for |
| an event | `type` (the event's name in snake case), `epoch`, `number`, `source`, and one more key, which the table below gives |
| the end | `type` (`ended`), the fields of the API's `Ended`, and `resubscribe` |

The key an event adds, and what is under it:

| `type` | Key | Holds |
|---|---|---|
| `pane_appeared`, `pane_changed` | `pane` | the event's `pane` field, a whole `Pane` |
| `pane_closed` | `pane`, `reason`, `by` | the pane's id, the reported close reason, and the closing pane's id when known |
| `pane_type_event` | `event` | the event's whole message, `PaneTypeEvent` |
| `source_changed` | `status` | the event's `status` field |
| `machine_link_changed` | `machine_link` | the event's whole message, `MachineLinkChanged` |
| `machine_removed` | `removed_source` | the event's `source` field, renamed because the envelope has a `source` |
| `plugin_record_set`, `plugin_record_removed` | `record` | the event's whole message |
| `plugin_event` | `event` | the event's whole message |
| `intent_ended` | `intent` | the event's whole message, `IntentEnded` (6.2) |

These are today's keys, with `intent_ended` and `machine_link_changed` added. A new event says its
key in this table.

A message prints by one mechanical rule:

- An object's keys are the schema's field names. A message is an object, a repeated field an
  array, a map an object.
- An enum is its value's name, lowercase, without the enum's prefix. A value this build does not
  know prints as its number.
- An `optional` field that is unset is `null`. A field without presence that is unset prints its
  zero.
- A oneof prints a key with the oneof's name holding the name of the arm that is set, and the arm
  itself under its own name. An unset oneof prints `null` for the oneof's name. Today only the arm
  prints.
- A plugin's `value` prints as the JSON it holds.
- An integer prints as a JSON number with every digit. `epoch` is drawn from the whole unsigned
  64-bit range, so a reader that compares epochs must not parse them as doubles.

Two checks hold the stream:

- The descriptor comparison in `crates/zeno-baseline` already fails a renamed field, enum value
  or oneof unless the API's minor was raised. It stays.
- A golden file is new: a recorded stream with a snapshot, one of every event and the `ended`
  line, covering an absent field, an unset oneof, an unknown enum value, an integer past 2^53, an
  empty array and an array holding `null`. A test prints the same messages and compares. The
  golden file is held as the schema is: a copy as the last release shipped is kept beside it, and
  the file may differ from that copy only when the API's minor is above the copy's. So a change to
  the envelope or to the reflection rule, which no descriptor shows, cannot share a minor with the
  old stream, and editing the file alone does not hide one.

`zeno window --json` makes no promise, and uses section 3's names wherever it prints a fact the
table lists. The changes that brings: `state_since_ms` for `since`, `unread_input.since_ms` for
its `since`, `rest` for `idle_since_ms`, `wait` for `facts.waiting`, `name` absent for an unnamed
pane with `label` as what the window shows, `given_name` gone, `pending` for `compaction`, `can`
for `clearable`, and `state_source` printing `osc7501` and `link`.

## 8. Three plugins against it

Each is whole, apart from message wording kept from today's file where marked. None keeps a flag
for what it has asked, a table of what is in flight, a retry timer or a handler for
`daemon.started`. Each plugin's existing tests stay and pass, changed only where a behavior change
is named below.

One thing is not carried over: what today's plugins saved about notices already sent, which is
`nudged`, the `told_` keys, `parent_told`, `wait_noticed` and `previously_told`. On the first
takeover by the release that ports a plugin, a notice already sent for an episode that is still live
can be sent once more. Zeno is before version one and keeps no import path for the old keys
(Fencil: `plugin-ports-import-no-old-markers`), and the release notes say so. The tests of importing
an older daemon's markers go with the markers. A handoff between two daemons that both have the port
repeats nothing, since each operation's record goes with the store, and the handoff tests hold that.

### 8.1 `compaction`

Today: 169 lines, six store flags for each pane (`context`, `crossed`, `nudged`, `nudge_said`,
`asking`, `nudging`), resets on `pane.opened` and `daemon.started`, and an `intent.done` handler
that decides what each ending means for each flag.

    local function percent(value)
      if type(value) ~= "number" then return nil end
      local whole = math.floor(value + 0.5)
      if whole >= 1 then return math.min(whole, 100) end
    end

    -- nudge_body(used, nudge_at, compact_at, takes_focus) is today's, unchanged.

    zeno.watch_panes({ "pane.facts", "pane.session", "pane.harness", "pane.moved" },
      { owned = true },
      function(pane)
        if not pane.harness or not pane.can.compact then return end
        local used = pane.facts.context_used
        local episode = pane.pane .. ":" .. pane.context_generation
        if pane.compacting_itself then
          -- An agent compacting its own context is left to it: what is queued is taken back,
          -- and what was already said for this crossing stays said.
          pane:cancel("threshold:" .. episode)
          return pane:cancel("nudge:" .. episode)
        end
        if not used then return end

        local cfg = pane:config()
        local at, nudge = percent(cfg.compact_at), percent(cfg.nudge_at)
        local guards = pane:expect("context_generation", "compacting_itself")
        local past_at = at and used >= at

        if past_at then
          pane:compact{
            operation = "threshold:" .. episode, expect = guards, unless = { "pending" },
            retry_after = false,
          }
        else
          -- Under the threshold, or the threshold moved: the next crossing is a new one.
          pane:forget("threshold:" .. episode)
        end

        if not (nudge and used >= nudge) then
          -- Under its threshold, or the threshold moved or went: the next crossing is a new one.
          pane:forget("nudge:" .. episode)
        elseif past_at then
          -- The compaction takes over. A nudge not posted yet is taken back, and one that was
          -- posted stays said.
          pane:cancel("nudge:" .. episode)
        else
          zeno.post{
            to = pane.pane, about = pane.pane, operation = "nudge:" .. episode,
            expect = guards, unless = { "pending" }, retry_after = "1m",
            body = nudge_body(used, nudge, at, pane.can.compact_focus),
          }
        end
      end)

    zeno.on("intent.ended", function(ev)
      if ev.outcome == "done" and not ev.already then
        zeno.log.info(ev.intent == "compact" and "compacted" or "nudged", { pane = ev.pane })
      elseif ev.intent == "post" and ev.attempt == 1 then
        zeno.log.warn("nudge_not_posted", {
          pane = ev.pane, why = ev.reason or ev.outcome,
          impact = "the agent was not told to compact itself; it is tried again in a minute while "
            .. "its context stays past the threshold",
          check = "whether messages reach this pane at all (`zeno msg post`)",
        })
      end
    end)

What each line of today's bookkeeping became:

| Today | Now |
|---|---|
| `crossed`, `nudged`: once for each crossing | the operation is named for the pane and its context generation and its ending is remembered. Falling back under the threshold calls `forget`, so the next crossing is a new operation, a threshold that was raised and crossed again included. Passing the compaction threshold only cancels the nudge, so a nudge already posted is not posted again when the context falls back between the two thresholds |
| `asking`, `nudging`: one request at a time | a repeat of an operation in flight submits nothing |
| `context` and the reset when it changes | a new generation is a new operation; `expect` refuses a request that outlived its context |
| "the threshold has had its one try" | `retry_after = false` |
| a compaction refused for the pane's rate is asked again a minute later | 5.4's rule for `rate_limited` |
| `zeno.after("1m", ...)` after a refused nudge | `retry_after = "1m"`, and the watch runs again then |
| `nudge_said`: the warning is logged once | `ev.attempt == 1`, which a guard's refusal does not count toward |
| `withdraw`, and the `cancelling` state | `pane:cancel` and `pane:forget`, which cost nothing when nothing is queued |
| `pane.facts.compacting` | `pane.compacting_itself`, which Claude Code's own report now sets (3.2). It is also a guard, and what is queued when the report comes is taken back |
| `enabled == false` for the pane | the runtime runs no watch for that pane and cancels what the plugin queued (5.2) |
| resets on `pane.opened`, `daemon.started`; `zeno.retry` on `lost` | nothing: 5.4, and a watch runs when a pane opens |
| `config.changed`, `resync` listeners | a watch runs after both |

Three behaviors change. A nudge refused because a compaction was pending is tried again a minute
later, or at once when the compaction produces a new generation, where today it is tried again at
the pane's next event. A nudge still queued when the agent starts compacting by itself is taken
back, where today it is posted. And the log line `compacting`, written when the compaction is
asked for, becomes `compacted`, written when it is done.

### 8.2 `helpers`

Today: 400 lines, of which about 150 are `watches`, `pending`, `orphans`, `parent_draft`, the
`told_*` keys, the retry timer and the `intent.done` handler, and it reads ten fields the daemon
fills for this plugin alone. What it decides is unchanged: tell a helper's parent once when the
helper is stuck, blocked, waiting too long or at rest without having reported; tell the person
when a blocked helper's parent has not answered in time; close an orphan once it is at rest; tell
the person which orphans are still running.

    -- name(pane), shown(pane), span(ms), note(pane, need, now_ms) and orphans_body(orphan, running)
    -- keep today's wording. They read pane.pane for pane.id, nil where today has "", pane.wait
    -- for the wait and its limit, and pane.unread_input for pane.unread.

    local function to_parent(pane, kind, episode)
      return "parent:" .. pane.pane .. ":" .. kind .. ":" .. episode
    end

    local function told(pane, kind, episode)
      local intent = pane:intent(to_parent(pane, kind, episode))
      return intent ~= nil and intent.outcome == "done"
    end

    -- What the helper needs somebody for: a kind, the episode it is, the fields that guard it,
    -- when it began, and when the wait before saying so starts.
    local function need(pane)
      local unread, block, wait = pane.unread_input, pane.block, pane.wait
      if unread then
        return { kind = "stuck", episode = unread.number, guard = { "unread_input" },
                 since_ms = unread.since_ms, from_ms = unread.since_ms }
      elseif block then
        return { kind = "blocked", episode = block.number, guard = { "block", "wait" },
                 since_ms = block.since_ms, from_ms = block.since_ms }
      elseif pane.state == "waiting" and wait then
        -- As today: a declared wait, unless nothing but its own limit ends it.
        if wait.source == "declared" and (wait.ends_on or not wait.limit_ms) then
          return { kind = "waiting", episode = wait.number, guard = { "wait" },
                   since_ms = wait.since_ms, from_ms = wait.since_ms }
        end
      elseif pane.rest and pane.work and not pane.work.reported then
        -- A parent told that the wait ran long is not told again when it runs out.
        if wait and wait.ran_out and told(pane, "waiting", wait.number) then return end
        -- A helper whose own helpers are still at it has not finished. Look again when one of
        -- them changes, and when it gains or loses one.
        zeno.again{ panes = { parent = pane.pane } }
        for _, helper in ipairs(zeno.panes{ parent = pane.pane }) do
          if not helper.rest then return end
        end
        return { kind = "unreported", episode = pane.work.number, guard = { "work", "rest" },
                 since_ms = pane.work.since_ms, from_ms = pane.rest.since_ms }
      end
    end

    local function watch_helper(pane, now_ms)
      local cfg, needs = pane:config(), need(pane)
      if not needs then return end
      local wait_ms = zeno.duration_ms(needs.kind == "waiting" and cfg.wait_after or cfg.settle)
      local parent = zeno.pane(pane.parent)

      if now_ms < needs.from_ms + wait_ms then
        zeno.again{ at_ms = needs.from_ms + wait_ms }
      elseif parent and not parent.in_reach then
        zeno.log.info("held", { helper = pane.pane, parent = pane.parent, need = needs.kind })
        zeno.again{ pane = pane.parent }
      else
        zeno.post{
          to = pane.parent, between = { pane.pane, pane.parent }, about = pane.pane,
          operation = to_parent(pane, needs.kind, needs.episode),
          expect = pane:expect("parent", table.unpack(needs.guard)), unless = { "out_of_reach" },
          body = note(pane, needs, now_ms),
          data = { log = "told",
                   fields = { helper = pane.pane, parent = pane.parent, need = needs.kind } },
        }
      end

      if needs.kind == "blocked" then
        local at_ms = needs.since_ms + zeno.duration_ms(cfg.escalate_after)
        if now_ms < at_ms then
          zeno.again{ at_ms = at_ms }
        elseif zeno.person.in_reach then
          zeno.post{
            to = "@human", track_reply = true,
            about = pane.pane, operation = "person:" .. pane.pane .. ":" .. needs.episode,
            expect = pane:expect("block"),
            body = string.format(
              "%s, a helper of %s, has been at a dialog for %s, and its parent has not answered it. "
                .. "Only somebody at its pane can answer it now, so Zeno tells you, once. "
                .. "`zeno pane show --pane %s` brings it forward.",
              shown(pane), parent and shown(parent) or pane.parent,
              span(now_ms - needs.since_ms), address(pane)),
            data = { log = "escalated", fields = { helper = pane.pane } },
          }
        end
      end
    end

    -- When an orphan may close: once it has been at rest, as an orphan, for its settle time.
    local function close_at_ms(pane)
      if not pane.rest then return nil end
      return math.max(pane.rest.since_ms, pane.orphan.since_ms)
        + zeno.duration_ms(pane:config().settle)
    end

    local function watch_orphan(pane, now_ms)
      local orphan, closes_at_ms = pane.orphan, close_at_ms(pane)
      if closes_at_ms and now_ms >= closes_at_ms then
        return pane:close{
          operation = "orphan:" .. pane.pane .. ":" .. orphan.number, with_parent = true,
          expect = pane:expect("orphan", "rest"),
          data = { log = "orphans_closed", fields = { parent = orphan.parent } },
        }
      elseif closes_at_ms then
        zeno.again{ at_ms = closes_at_ms }
      end

      -- One notice for each closing of a parent, naming its orphans on this daemon that are not
      -- about to close.
      local notice_at_ms = orphan.since_ms + zeno.duration_ms(zeno.config.settle)
      if now_ms < notice_at_ms then return zeno.again{ at_ms = notice_at_ms } end
      if not zeno.person.in_reach then return end
      local running = {}
      for _, other in ipairs(zeno.panes{ owned = true, parent = orphan.parent }) do
        local at_ms = other.orphan and not other.orphan.kept and close_at_ms(other)
        if other.orphan and not other.orphan.kept and not (at_ms and now_ms >= at_ms) then
          table.insert(running, name(other))
        end
      end
      if #running == 0 then return end
      table.sort(running)
      zeno.post{
        to = "@human", track_reply = true,
        -- One conversation for the closing, whichever orphan raises it: the person's with the
        -- closed parent, as today. `about` is only where the banner leads and what is guarded.
        between = { "@human", orphan.parent }, about = pane.pane,
        operation = "orphans:" .. orphan.parent .. ":" .. orphan.parent_closing,
        expect = pane:expect("orphan"), body = orphans_body(orphan, running),
        data = { log = "orphans_told", fields = { parent = orphan.parent } },
      }
    end

    zeno.watch_panes(
      { "pane.state", "pane.turn", "pane.unread_input", "pane.parent", "person.reach" },
      { owned = true, helper = true },
      function(pane)
        local now_ms = zeno.now_ms()
        if not pane.orphan then return watch_helper(pane, now_ms) end
        -- An orphan a person took over is theirs: it is neither closed nor reported on.
        if not pane.orphan.kept then return watch_orphan(pane, now_ms) end
      end)

    -- Today's log lines, each written when the thing it names has happened.
    zeno.on("intent.ended", function(ev)
      if ev.outcome == "done" and not ev.already and ev.data then
        zeno.log.info(ev.data.log, ev.data.fields)
      end
    end)

What each piece of today's bookkeeping became:

| Today | Now |
|---|---|
| `told_<kind>` keys, `was_told`, `remember_told` | the operation names the pane and the episode's number, and its `done` is remembered. `pane:intent` reads that back where one notice depends on another |
| `pending[submission]`, `watch.parent_submission`, `watch.person_submission` | a repeat of an operation in flight submits nothing |
| `parent_draft`, `delivery_key`, the body kept in the store | the operation. Its `data` holds the rendered notice for a retry, including through a handoff. If the first try already posted, its record answers the retry (4.4) |
| `retry_ms`, `watch.retry_at_ms`, the shared timer, `due_ms`, `schedule` | `retry_after`'s default, and `zeno.again` for the real deadlines |
| `parent_busy`, `hold_notice`, the `parent_busy` and `unreachable` reasons | the parent's own `in_reach`, on any machine, with `zeno.again{ pane = }` to look again when it changes; `unless = { "out_of_reach" }` refuses a post whose parent went out of reach after the watch looked; the runtime carries the post to the parent's machine |
| `at_work`, recomputed for every helper on every event | `zeno.again{ panes = { parent = pane.pane } }`, which runs the watch when one of the helper's own helpers changes, arrives or leaves |
| `tell_maker`'s choice of the helper and parent's conversation | `between` |
| `expect_lifecycle_revision`, `expect_rest_since_ms`, `block`, `orphaned_at_ms` | `expect` on the parent and on the episodes the judgment read, each with every field the watch saw |
| `close_orphan`, its rest witness, and its mark that the helper closed with its parent | `close` with `with_parent`, which makes the daemon check that the pane is at rest as it closes |
| `orphans` table, its `sent`, `held`, `closing`, `submission` | one banner operation for each closing of a parent, raised by whichever orphan's watch runs first |
| `watches` table, `keep_watch`'s twelve keys, `stretch` | `pane.work`, which the daemon keeps for every pane |
| `work_since_ms`, `rest_since_ms`, `last_post_ms`, `asked_since_post`, `wait.*`, `facts.lifecycle_revision`, `facts.wait_*` | `turn`, `work`, `rest`, `block`, `wait` and `in_reach` |
| `facts.parent_told`, `facts.wait_noticed`: what an older daemon had already said | nothing (section 8's opening) |
| the `intent.done` handler | a listener that only logs |

Three behaviors change. A banner about orphans is still posted in the person's conversation with
the closed parent, and now leads to the first orphan whose watch ran, where today it leads to the
parent, which no longer has a pane. The log lines `held`
and `orphans_held` were written once for each holding: `held` is now written each time the watch
finds the parent out of reach, and `orphans_held` is gone. And the first-upgrade repeat that
section 8 opens with.

### 8.3 `budget`, a plugin somebody else might write

It warns once when an agent's session has cost more than a setting, offers to stop the agent, shows
the cost on the pane, publishes it for a dashboard, and lets the person change one pane's limit
from the omni bar.

    -- plugin.toml:  name = "budget", api = "0.3"
    -- The limit is compared when an answer is heard, in the handler that acts on it. The close
    -- it then submits is guarded by the session alone, so a limit changed in the moment between
    -- the answer and the close does not stop it.
    --   [settings.limit_usd]  type = "number", default = 20

    local STOP = "Stop it"
    local function raise_to(limit) return "Raise the limit to $" .. limit * 2 end
    local function limit_of(pane)
      return pane:store():get("limit_usd") or pane:config().limit_usd
    end

    local watch = zeno.watch_panes({ "pane.facts", "pane.session" }, { owned = true },
      function(pane)
        local cost = pane.facts.cost_usd
        if not cost then
          pane:undecorate("cost")
          return pane:delete_record("budget", "cost")
        end
        local limit = limit_of(pane)
        local over = cost >= limit

        pane:decorate("cost", {
          kind = "badge", text = string.format("$%.2f", cost), tone = over and "warn" or "neutral",
        })
        pane:set_record("budget", "cost", { usd = cost, limit_usd = limit, over = over })

        if over then
          -- Stopping is offered only for an agent whose session Zeno knows, so that an answer
          -- given late can be held to the agent it was about.
          local options = { raise_to(limit) }
          if pane.session then table.insert(options, 1, STOP) end
          zeno.post{
            to = "@human", track_reply = true,
            about = pane.pane,
            operation = table.concat({ "over", pane.pane, tostring(pane.session), limit }, ":"),
            expect = pane:expect("session"),
            body = string.format("%s has spent $%.2f, past its $%.2f limit.",
              pane.callsign or pane.pane, cost, limit),
            options = options,
            data = { session = pane.session or false, limit_usd = limit },
          }
        end
      end)

    zeno.on("msg.answered", function(ev)
      -- An answer acts only on the session and the limit its post named: the person may answer
      -- late, and an answer may be delivered twice.
      local pane = zeno.pane(ev.pane)
      if not pane or (pane.session or false) ~= ev.data.session then return end
      if limit_of(pane) ~= ev.data.limit_usd then return end
      if ev.answer == STOP then
        pane:close{ operation = "stop:" .. ev.operation, expect = pane:expect("session") }
      elseif ev.answer == raise_to(ev.data.limit_usd) then
        pane:store():set("limit_usd", ev.data.limit_usd * 2)
        watch:run(pane.pane)
      end
      -- A typed reply has no `answer` and changes nothing.
    end)

    zeno.action("set_limit",
      { title = "Budget: set this pane's limit", pane = "required", interactive = true },
      function(ctx)
        local limit = tonumber(ui.input{ title = "Limit in dollars", placeholder = "20" } or "")
        -- The prompt may have been up a while, so the pane is read again before it is acted on.
        local pane = zeno.pane(ctx.pane.pane)
        if not limit or not pane then return end
        pane:store():set("limit_usd", limit)
        watch:run(pane.pane)
      end)

It uses a watch, a decoration, a record, a banner with options and `data`, the answer event, a
guarded close, an interactive action with `ui.input`, the pane's store and a setting. Naming the
operation `over:<pane>:<session>:<limit>` is all it takes to warn once for each session at each
limit: a raised limit is a new operation. The banner's `data` carries the session and the limit it
was raised for, the home keeps it with the question (5.9), and the answer's handler acts only when
the pane still has both. A limit changed away and back to the same figure counts as the same
limit, since raising it is still what the person asked for. No event announces a change to the
plugin's own store, so the two handlers that change the limit call `watch:run`.

## 9. What changes from today

Each line is a change to the tree. The card that builds it cites the section.

**Names (section 3)**

1. `Pane`: `state_since_ms` replaces `since_ms` under a new field number, since it dates another
   state (6.5); `last_input_ms` to `last_input_at_ms`, `context` to `context_generation`;
   `callsign`, `name`, `harness`, `session`, `parent` become `optional`; the oneof `body` is renamed
   `kind`; `ConversationTarget.daemon_id` to `daemon`; `StateSource` gains `LINK`, and an
   unreachable pane says it and drops what it can no longer stand behind.
2. `Pane` gains the episodes `turn`, `work`, `rest`, `block`, `wait` and `orphan`, a `number` on
   `unread_input`, and `in_reach`, `compacting_itself`, `pending` and `can`, for every pane.
   `idle_since_ms` and `facts.waiting` leave for `rest` and `wait`. Episode numbers and dates are
   kept through a restart and a handoff. A person taking over an orphan sets `orphan.kept` and
   publishes it.
3. A change to `last_input_at_ms` alone publishes nothing. A client that waits for an event for
   each keystroke stops getting one, and the two tests that assert that event change.
4. `Post` and `NewPost`: `delivery` replaces `urgent` and `when_idle`; `options` replaces
   `answers`; `override` is decided when the post is kept; `between`. `Policy`: `delivery`
   replaces `when_idle`, `may_override` replaces `urgent`; `paused` moves to the group.
   `Group.name` to `group`.
5. Plugin publications: `value`, a message that keeps integers, replaces `json`; `source`, `pane`
   and a time on all three messages; `durable` said.
6. The daemon protocol takes the same names where it holds the same fact: `cwd` to `directory`,
   `agent` to `harness`, `session_id` to `session`, `label` to `name`, keeping their field
   numbers. `pending` is a new field and `pending_compaction` is retired (6.5).
7. `window --json` takes the names (section 7).

**Verbs (section 4)**

8. One guard vocabulary, `expect` and `unless`, with a table of which verb takes which guard, who
   checks it and when. No guard is dropped on the way to another machine.
9. One `operation` in place of `op`, the submission id, `delivery_key` and `key`. Its name belongs
   to the caller alone. The daemon that was asked binds each use of it to its target before
   sending and numbers the use's tries, the daemon that acts keeps one record for the use, both
   through a restart, and a repeat is answered from that record. A checker runs these rules as a
   model, `docs/models/verbs.qnt`.
10. Six verbs in place of nine intents; `pane.close` takes guards and `with_parent`, which checks
    rest itself; `msg.ring` and `pane.type` are public requests and CLI verbs; cancel is a request
    of its own. A person's or program's compaction or clear replaces any queued one, as today, and
    a plugin's never does.
11. One ending for each try, `intent.ended`; `gave_up` only for work that did nothing; `unknown`
    with `no_answer` or `interrupted`; `lost` and `zeno.retry` gone; the daemon resends a try
    across a lost link, to the daemon its use is bound to, under the try's number and deadline.
12. Every verb is carried to the machine that runs its pane, with who called it, or refused
    `peer_too_old`. A daemon built before pane types is shown as `too_old` and shares no panes or
    groups until it is replaced.

**Lua (section 5)**

13. The Lua pane, group, entry and post records are the API's. A holding stays Lua's own, with its
    delivery facts (3.5).
14. The runtime keeps what is in flight, paces retries, remembers endings, and cancels a
    turned-off plugin's queued work; `zeno.watch`, `zeno.watch_panes`, `zeno.again`,
    `pane:expect`, `pane:intent` and `forget`.
15. Events: `pane.changed`, `pane.turn`, `pane.parent`, `machine.changed` and `msg.answered` are
    sent; `pane.lifecycle`, `pane.wait`, `pane.rest`, `pane.orphaned`, `busy.changed` and
    `link.changed` are gone; `msg.posted`, `msg.read` and plugin events change shape; a kind nobody
    sends is an error; `scope = "all"` hears linked machines' panes; events come in batches.
16. `zeno.post` with `track_reply` delivers an answer at least once to the plugin that posted it.
    `ui.pick`, `ui.input` and `ui.confirm` suspend their handler until the person answers or
    dismisses the prompt.
17. `api` is a version string; a plugin's identity is its name and where it came from, for its
    store, operations and tracked posts; arrays survive JSON and `zeno.null` holds a place in one;
    `zeno.at` is new and `zeno.every` returns a timer; `durable`; decorations take `kind` and
    `text`; `pane:emit`; an action or command says when it is `interactive`.
    `zeno.group_defaults` merges field by field, lays a named rule over the default, may be
    called again, and shares one default with the daemon.
18. Calls that change shape or go: `zeno.holding` takes a filter table; `zeno.cancel` takes an
    operation; `zeno.busy`, `zeno.retry`, `zeno.tell_person` and the nine intent calls are
    gone; an action carried to another machine keeps its caller.
19. The reference table, the generated reference and its four tests.
20. The five built-in plugins rewritten against it, and the Rust that computed
    `pane.lifecycle`'s facts for two of them replaced by the episodes every pane has. No fact a
    plugin reads today is removed before the plugin's port passes its existing tests. What the
    plugins saved about notices already sent is not imported, so the first upgrade can repeat one
    notice for an episode still live (section 8).

**API (section 6)**

21. Daemon-to-daemon messages leave `zeno_api.proto` and are versioned with the daemon protocol,
    the feed of panes and shared groups included, whose messages get a wire check of their own.
22. `IntentEnded`; `api.operation`; `standing` and `submission` on a queued verb's answer;
    `plugin.list_actions`; `plugin.run_action` with two panes and refusals for an unknown action
    and for one that needs a window.
23. `Features`' rule, its file, the file's shipped copy and its test. `Client.name`'s grammar. A
    golden file for `zeno events --json`, held to its own shipped copy, and a oneof printing its
    name (section 7).

## 10. Noticed outside this document's scope

For a later pass over file formats and the CLI's grammar:

- A group's policy file and `zeno msg group --json` spell delivery `"when-idle"`. Section 3.4's
  word is `when_idle`.
- `zeno msg post` takes `--now` and `--when-idle` as two flags that exclude each other, where
  the field is one `delivery`.
- `zeno pane send` and the type verb are two CLI spellings of typing into a pane. This document
  gives the second as `zeno pane send --when-ready`; a verb of its own may read better.
- `zeno msg ring` and `zeno pane cancel` do not exist yet and need their grammar.
- `plugin.toml`'s `api` changes type (section 2). A package that replaces a built-in plugin says
  so in `[packages.<name>] replaces`, which 5.1's identity rule assumes it can.
- `docs/lua-plugins.md` keeps its section numbers, and the sections this document replaces hold
  one line pointing here. Comments in `crates/`, `proto/zeno_daemon.proto` and `AGENTS.md` that
  cite its sections 6, 11, 12, 14 or 16 for the API can cite this document instead.
