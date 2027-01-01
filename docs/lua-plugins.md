# Lua plugins: the runtime and its primitives

A plugin is standard Lua 5.4 code that runs inside `zeno-daemon` and decides what Zeno does
across panes: when to compact an agent, when to tell a parent its helper is stuck, when to wake a
pane. This document is the design the runtime that loads plugins was built from: its crates and
threads, sandbox, store, timers, scope across machines, code distribution, configuration and
tests. It was written before any of it was built, and each section says what was planned.

**The Lua API, its events and intents, the UI slots, actions, commands and what plugins publish
are no longer described here.** [`contracts.md`](contracts.md) is their design, and the sections
that held them (6, 10.3, 11.1 to 11.6, 12, 14, 16 and 17.2) now only point there, so that a
section number cited from the code still resolves. `zeno docs plugins` is the reference for
what a release does.

Five Fencil rulings fix the architecture, and this document specifies what they decided without
reopening it:

| Ruling | What it settles |
|---|---|
| `lua-agent-plugins` | Zeno's own agent automations are rebuilt as shipped Lua plugins on user-facing primitives. Rust keeps per-byte work, readiness-gated typing, delivery, attribution and durability. A port never weakens tests. |
| `lua-runtime-placement-and-scope` | Lua runs in each pane's owning daemon. Listeners are `scope = "local"` unless they ask for `"all"`. Built-in plugins ship in the daemon data archive, user code is pushed over the daemon protocol and cached. State sits behind a `PluginStore` trait over atomic JSON files. Timers run on the daemon's clock. |
| `lua-ui-and-cli-surfaces` | Omni bar prompts, messages to the person, keyed pane decorations, custom API records and events, named actions, and plugin-declared CLI subcommands. Core CLI verbs stay in Rust and win. |
| `config-toml-and-init-lua` | Settings stay in `config.toml`, including `[plugins.<name>]`. `init.lua` holds code. Lua reads settings and never writes them. |
| `package-fetching-and-pinning` | One package manager fetches harness directories, plugins and themes. This document says only where a package's plugins enter the runtime. |

A sixth, `osc-7501-and-7577-adoption`, settles that every status event carries its source and how
the sources rank: hook report, then screen manifest, then OSC 7501.

Code is cited by file and identifier, not by line, so that a citation survives the edits around it.
Paths under `crates/zeno-daemon/src/` are written from `daemon/`.

## 1. What has to be rebuilt

The primitives come from the four features the rulings name, not from a blank API. For each one
this section lists what it reads, what triggers it, what it times, what it remembers, what it does,
and which conditions make its actions safe. Section 2 is their union.

Three facts hold for all four, and each one constrains the design:

- **They share one thread.** `run` in `daemon/messages/doorbell.rs` parks, then calls
  `compact_nudges::look`, the doorbell's own `look` (which runs the compaction typist),
  `stalls::look`, `parents::look`, `waits::look` and `attention::look`, and sleeps for the shortest
  delay any of them returned. `Doorbell::nudge` is the only thing that wakes it early.
- **They read the daemon's clock**, `now` and `now_ms` in `daemon/clock.rs`, which a test can hold
  and advance (`docs/testing.md`). Their unit tests pass explicit times to pure `judge` functions,
  and an integration test that does not hold the clock shrinks the timings through
  `ZENO_DAEMON_*_MS` environment variables that only a debug build reads.
- **They all read one status type.** `zeno_msg::Activity` (`Working`, `Blocked`, `Idle`,
  `Waiting`, `Stuck`) comes from `presence::activity`, which merges the pane's agent state, its
  declared wait and its unread input. None of the four looks at where the state came from, though
  the pane record has it as one boolean, `state_reported`.

### 1.1 Compaction

`daemon/compaction.rs` holds the per-pane state, `zeno-core/src/compaction.rs` resolves
thresholds, `daemon/messages/compacts.rs` types the line through `daemon/messages/typist.rs`, and
`daemon/messages/compact_nudges.rs` posts the nudge.

| | |
|---|---|
| **Reads** | Context used, as a percent (`report.context_used`). Whether the report cleared the context or changed session. Whether the harness is compacting by itself (`PaneIo::compacting_by_itself`). The harness id and the pane's directory. The two thresholds, `compact_at` and `compact_nudge_at`, resolved per key from the pane's own setting, then the longest matching `[[directory]]`, then `[harness.<name>]`, then the root (`Placed::resolve`). Whether the harness can compact at all (`agent_compacts`). The manifest's compact and clear lines. |
| **Triggered by** | An agent's report (`Session::report`). A change of agent or directory. A person or agent asking (`PaneRequest.Compact`, `.Clear`). New rules from the config, a per-pane override, a manifest reload. The agent leaving the pane. A handoff arriving. Every doorbell pass, for typing and for posting the nudge. |
| **Times** | Nothing of its own: a threshold is crossed when a report says so. Typing reuses the doorbell's `QUIET` (3 s), `STILL` (500 ms), `MOVING` (5 s), `SETTLE` (1 s), `ANSWER` (5 s), `LOOK_AGAIN` (5 s) and `PRESSES` (6). |
| **Remembers** | `Compaction`: the line wanted and who wanted it (`Asked` or `Threshold`), a follow-up prompt, `crossed`, the last `used`, a nudge owed, `nudged`, `nudge_refused`. All in memory. Only `nudged` crosses a handoff. The typist's own bookkeeping is local to the doorbell thread. |
| **Does** | Types the compact line as `Input::Chore`, and the follow-up as `Input::Ring`. Presses Return again while the prompt holds only that line. Publishes `pending_compaction` on the pane record. Posts the nudge as `@zeno` in the agent's own group (`tell_alone_as_zeno`). Writes `daemon.compact.*` to the run log. |
| **Safe because** | A threshold fires once per crossing (`crossed`). An ask outranks a threshold: `crossed()` does nothing while something is wanted. No nudge while a compaction waits, none at or above `compact_at`, none to a harness that cannot compact. Typing needs the agent idle or waiting, no input for `QUIET`, a still screen, and a prompt that reads `AtPrompt::Empty`. A second look ends the attempt if anyone typed since. Wakes for the pane are held while it compacts. |

One gap the port has to close: `pane.compact` takes no expected session, has no guard against work
already pending, and carries no operation id (`compact` in `daemon/api/acting.rs`, `Compaction::ask`).
A second request replaces a person's follow-up. A plugin acts on a fact a moment old, so it would
hit this race more often than a person does. Section 6.2 gives the request its conditional form.

### 1.2 Helper monitoring

`daemon/messages/parents.rs`, with `busy.rs` for asking another machine whether a parent is busy.

| | |
|---|---|
| **Reads** | For each helper: its `Activity`, who typed its current turn (`TypedBy::Someone`, `Doorbell` or `Chore`), the turn's serial, a declared wait and when it began, when it became blocked, input its program left unread, when it last posted, whether any of its own helpers is at work, whether anybody asked it something since. For its parent: whether the parent's pane is on this machine, and whether the parent is busy. Whether the person can be reached (`human_in_reach`). Which helpers are closing and at rest. |
| **Triggered by** | Every doorbell pass. A parent's pane closing (`Session::orphan`, or `PaneRequest.MakerClosed` from another machine). A parent reopening. A handoff arriving. |
| **Times** | `SETTLE` 10 s before a need is told. `ESCALATE_AFTER_SETTLES` 180, so the person hears after 30 min. `waiting_limit` 10 min for a declared wait. `ASK_AGAIN` 1 min for a parent not found. `ASK_BUSY_AGAIN` 5 s and `ANSWER_STANDS` 10 s for busy answers. `NOTHING_DUE` 1 min as the longest sleep. |
| **Remembers** | `Parents` and a `Watch` per helper: since when it has worked, the `Need` it has and since when, what was told and for which stretch, what was escalated, what is held because the parent is busy, when to retry. In memory. `parent_told`, `block` and `wait_noticed` cross a handoff on the pane; nothing is on disk. |
| **Does** | Posts to the parent as `@zeno` (`tell_maker`), routed to the group's home machine when that is elsewhere. Posts to the person (`tell_escalations`, and the orphan notice). Closes an orphaned helper once it is at rest (`Session::close_with_parent`). Reopens helpers with their parent. Asks other machines whether a parent is busy and who it is. Writes `msg.helper.*`. |
| **Safe because** | A need must hold for a settle before it is told. It is told once per stretch of work, per wait and per block. A busy parent is not told; the notice is held. A turn typed by a chore is not work. Escalation needs the person in reach. Closing rechecks "at rest" under the session lock. Nothing is looked at during a handoff. |

### 1.3 Stall notices

The built-in `stalls` plugin judges unread groups, and long dialogs, long waits and crashed agents
in panes nobody made. Group watches run on each group's home, and the long-dialog, long-wait and
crash watches run on each pane's owner (section 9). Rust supplies wake,
activity and read facts, records pane closes, guards the actions and answers `zeno msg who`.
The plugin keeps each member's episode under its first unread message and logs
`plugin.stalls.stalled`, `.moving` and `.untold_settled`.

### 1.4 The doorbell

`daemon/messages/doorbell.rs` types a wake into an agent's prompt when the prompt can take it.

| | |
|---|---|
| **Reads** | Per pane: `Activity`, the harness, whether its manifest can read the prompt, the session id, when input last arrived, when the screen last drew, when somebody last typed, unread bytes. The prompt itself, read fresh through `prompt::look` each time: `Empty`, `Holds(text)` or not readable. From messaging: who is woken for what, read cursors, whether the agent's hooks fetch its messages. |
| **Triggered by** | Its own loop, woken by `Doorbell::nudge` from agent reports, control requests, message reads, posts, peer links and busy answers. A post rings at once, outside the loop. |
| **Times** | The twelve constants at the top of the file, among them `QUIET`, `STILL`, `MOVING`, `ANSWER`, `COMMAND_ANSWER` (20 s), `HOOK_GRACE` (2 s), `PRESSES` and `AT_WORK_PRESSES` (20), and an exponential spacing of Returns at work capped at 2 min. |
| **Remembers** | Pending wakes, what was rung and when, what was left typed in a prompt, what is held. In memory, rebuilt on start from the messaging store's record of who was woken. |
| **Does** | Types into a pane (`PaneIo::queue` with `Input::Ring`, `Chore` or `TakeBack`). Takes back a ring whose message was read. Sets `wake_held` on the pane record. Writes `msg.ring.*`. |
| **Safe because** | `may_ring` and `waits_for` gate on activity, quiet input and a still screen. The prompt must read empty immediately before typing. A ring typed at work goes in without its Return. It stops if anyone typed after it. One line per pane at a time. |

## 2. The primitives the four need

Together the four read these facts, hear these events, keep this state, and ask for these
actions. The last column says which feature needs each: C compaction, H helper
monitoring, S stall notices. The doorbell needs none, because it stays in Rust (section 3.4).

| Primitive | Kind | Needed by |
|---|---|---|
| A pane's state, its source and since when | fact, event | C H S |
| A pane's facts: context used, declared wait, sub-agents, compacting by itself | fact, event | C H |
| A pane's harness, directory, session id | fact | C |
| What a harness can do: compact, clear, read its prompt | fact | C S |
| A session cleared, compacted or switched | event | C |
| An agent arriving in or leaving a pane | event | C H |
| Who typed the current turn, and its serial | fact, event | H |
| Input a program left unread | fact, event | H S |
| A pane's parent, its helpers, whether it is quiet or hidden | fact | H S |
| A pane opened, closed (and by whom), orphaned, reopened | event | H S |
| What each group member is holding unread | fact, event | S |
| When a participant last posted, and whether it was asked something since | fact | H |
| Whether a participant is busy, on any machine | fact | H S |
| Whether the person can be reached | fact, event | H S |
| Settings resolved for one pane: pane, then directory, then harness, then root | fact | C |
| A delay, a repeating tick, and a timer that survives a restart | timer | C H S |
| State per pane and per plugin that survives a restart and a handoff | store | C H S |
| Compact or clear a pane's agent, on conditions, with a follow-up | action | C |
| Post a message as `@zeno` to a participant or a group | action | C H S |
| Tell the person, with answers to pick from | action | H S |
| Wake a member again | action | S |
| Close an orphaned helper once it is at rest | action | H |
| Write the run log | action | C H S |

Three more primitives come from the rulings and the wake plugin, not from the four: pane
decorations, custom API records and events, and actions and CLI commands a person runs.

## 3. Rust and Lua, feature by feature

The rule from `lua-agent-plugins` is that Rust keeps mechanism with a guarantee and Lua takes the
decision and its timing. Applied to each feature:

### 3.1 Compaction

| Stays in Rust | Moves to the `compaction` plugin |
|---|---|
| The queue of what is to be typed: `Compaction::wanted`, the follow-up, and their order across the compaction turn. | Whether a report crossed `compact_at`, and that it fires once per crossing (`crossed`). |
| The typist: readiness, the second look, Return presses, giving up. | Whether a report crossed `nudge_at`, once per crossing (`nudged`), and the three reasons to withhold a nudge. |
| The manifest's compact and clear lines, and whether the harness can compact. | The nudge's wording. |
| That a person's ask outranks a threshold. It becomes the `unless = { "pending" }` guard on the request. | Resetting both flags when a session clears or switches, or the agent leaves. |
| Resolving a setting for a pane (`Placed::resolve`), generalized to any plugin's settings. | |
| The compaction and follow-up kinds in `pending` on the pane record. | |

`Compaction` loses `crossed`, `used`, `nudge`, `nudged` and `nudge_refused`. `compact_nudges.rs`
goes, and `Session::past_compact_at`, `past_nudge_at` and `nudges_due` with it.

### 3.2 Helper monitoring

| Stays in Rust | Moves to the `helpers` plugin |
|---|---|
| Who is a helper and who made it. The orphan queue, and `close_with_parent` rechecking "at rest" under the lock. | The `Watch` state machine: which `Need` a helper has, the settle, told once per stretch, the retry. |
| Reopening helpers with their parent (`helpers-close-with-parent` and `reopened-parent-brings-helpers` are owner-level rulings about what happens, and no timing is involved). | When to escalate to the person. |
| `TypedBy` attribution for each turn. | Holding a notice while the parent is busy, and dropping it. |
| Asking another machine whether a parent is busy (`Busy`), exposed as a fact. | Every message's wording. |
| Routing a post to the group's home machine. | How long an orphan must be at rest before it is closed (`helper-idle-to-close` is level `none`), timed from `rest_since_ms`. |
| What "at rest" means, and since when a pane has been (`Panes::closing`). | |

### 3.3 Stall notices

| Stays in Rust | Moves to the `stalls` plugin |
|---|---|
| `Service::holding`: who holds what unread, from the read cursors. | The `Episode` stages and all four timings. |
| `Service::wake_again` and the ring it causes. | Whom to tell, and when to hold a notice for a busy recipient. |
| Recording pane closes in the messaging store. | When a stall needs the person. |
| Routing a post to the group's home machine. | Long-block notices. Every message's wording. |

### 3.4 The doorbell

The doorbell stays in Rust whole. It is the readiness-gated typing the ruling names, it runs on
facts read within milliseconds of acting (the prompt, the last keystroke). A plugin learns a fact
only after it has crossed a queue, by which time the prompt may have changed. Its twelve constants
stay compiled in for v1.

Plugins reach it only through three requests: a post, which the daemon delivers by whichever path
reaches the recipient (`message-delivery-path`); `wake_again`; and `type_when_ready`, which runs the
same typist compaction uses. "Messaging behaviors" in the ruling means the decisions around these,
such as when a post is delivered and what a group's policy does. Those ports come after helpers and
stalls and need no primitive this document does not already have.

## 4. Crates and threads

### 4.1 Two places for the code

**`crates/zeno-lua`** is a new crate. It owns the `mlua` dependency, the sandbox, the Lua API,
the timer queue, the plugin loader, and the test runner. It depends on `zeno-core` for the run
log and on nothing of the daemon's. It sees the daemon only through three traits it defines:
`Host`, `Clock` and `PluginStore`.

**`crates/zeno-daemon/src/plugins/`** is a new module. It implements `Host` over `Shared`, owns
the worker thread, turns daemon events into observations, carries out intents, and holds the files.

We split it this way because `zeno plugin check` and `zeno plugin test` must run the real VM
with no daemon (section 15), and a crate the CLI can link without linking the daemon is what makes
that possible. It also keeps `mlua` out of `zeno-core`, which the Swift shell links.

`mlua` is used with its `lua54` and `vendored` features, so Lua is compiled from source into the
binary and no machine needs a Lua installed. The first step of building the runtime is proving
that this cross-compiles for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` under
the repo's `tools/zig`, the way mimalloc's C already does, and adding Lua and `mlua` (both MIT) to
`licenses/THIRD-PARTY.md`. We have not tried it. If it fails, nothing else in this document
changes, but the runtime card stops there until it is solved.

### 4.2 The traits

```rust
// crates/zeno-lua/src/host.rs

/// Everything the runtime asks of whatever it runs inside: a daemon, or a test.
pub trait Host: Send {
    /// The panes, groups and machines as they stand. Called once before each handler runs.
    fn world(&self) -> World;
    /// What each group member holds unread. Asked for only when a handler reads it.
    fn holding(&self) -> Vec<Holding>;
    /// Whether a participant is busy, as far as is known now.
    fn busy(&self, participant: &str) -> Busy; // Busy, Free, Unknown
    /// Calls an operation and returns at once: the try it began or found in flight, or how the
    /// operation ended already. A try's ending arrives as an `intent.ended` observation.
    fn call(&self, plugin: &PluginId, operation: &str, intent: Intent) -> Called;
    /// Takes back an operation's queued work. A try it stops ends `cancelled`.
    fn cancel(&self, plugin: &PluginId, operation: &str);
    /// Queues a record, an event, a decoration or a tag and returns at once. Returns the cap it broke,
    /// if it broke one. Never calls back into the runtime.
    fn publish(&self, plugin: &PluginId, publication: Publication) -> Result<(), Refused>;
}

pub trait Clock: Send + Sync {
    /// Wall time, in milliseconds since the Unix epoch.
    fn now_ms(&self) -> u64;
    /// Time since an arbitrary start that never goes backwards.
    fn monotonic(&self) -> Duration;
}

pub trait PluginStore: Send {
    fn load(&self, plugin: &PluginId) -> Result<Option<Stored>, StoreError>;
    fn save(&self, plugin: &PluginId, stored: &Stored) -> Result<(), StoreError>;
    fn remove(&self, plugin: &PluginId) -> Result<(), StoreError>;
    /// Every plugin's state as the bytes `save` would write, for a handoff.
    fn export(&self) -> Result<Vec<(PluginId, Vec<u8>)>, StoreError>;
    fn import(&self, states: Vec<(PluginId, Vec<u8>)>) -> Result<(), StoreError>;
}
```

`SystemClock` and `FakeClock` both live in `zeno-lua`. `FakeClock::advance(Duration)` moves both
readings together. In a daemon the runtime is given the daemon's own clock (`daemon/clock.rs`), so
a plugin's timers and the daemon's are read off one.

```rust
// crates/zeno-lua/src/runtime.rs

pub struct Runtime { /* the loaded plugins, what each registered, the timers, the breakers */ }

impl Runtime {
    pub fn new(
        host: Box<dyn Host>,
        clock: Arc<dyn Clock>,
        store: Box<dyn PluginStore>,
        limits: Limits,
    ) -> Runtime;

    /// Replaces the loaded set with `sources`, in layering order. Each plugin loads or is
    /// reported; one that fails leaves the others loaded.
    pub fn load(&mut self, sources: &[PluginSource], settings: &Settings) -> Vec<LoadReport>;
    pub fn reload(&mut self, plugin: &PluginId) -> LoadReport;

    /// Gives the observation to every plugin that listens for it (section 4.3).
    pub fn deliver(&mut self, observation: Observation);
    /// Runs timers that are due. Returns how long until the next one.
    pub fn run_timers(&mut self) -> Option<Duration>;

    pub fn run_action(&mut self, action: &ActionId, call: Call) -> Outcome;
    pub fn run_command(&mut self, argv: &[String], call: Call) -> Outcome;

    pub fn actions(&self) -> Vec<ActionSpec>;
    pub fn commands(&self) -> Vec<CommandSpec>;
    pub fn status(&self) -> Vec<PluginStatus>;
    /// Which observation kinds any loaded listener wants, so the daemon builds no others.
    pub fn wanted(&self) -> Wanted;
    /// Writes every dirty store now.
    pub fn flush(&mut self);
    /// Stops running handlers and timers until `resume`. What arrives meanwhile is kept, and
    /// timers that come due fire at `resume` (section 8.2).
    pub fn quiesce(&mut self);
    pub fn resume(&mut self);
}
```

### 4.3 One state per plugin, a pool of threads for all of them

Each plugin gets its own Lua state. A state has a queue and runs one piece of its work at a time, and a
pool of threads runs the states.

A state per plugin is what makes the memory cap, the instruction budget and the circuit breaker
(section 7) belong to one plugin. With a shared state a leak in one plugin exhausts the cap for all
of them, and a plugin can read or replace another's globals. The cost is that plugins cannot call
each other's functions. They talk through events and actions, which the daemon can log and limit.

The pool is what keeps a stuck plugin to itself. A plugin that waits on a dead network disk holds one
thread and no place in the pool, so the others go on hearing events, running their timers and
answering actions. A handoff, a reload and a `disable` do not wait for it either (section 8.2).

- **Within one plugin the order stays.** Its listeners run in the order it registered them, and it
  hears events in the order they happened.
- **Two plugins may hear one event in either order.** A plugin that needs another to go first waits for
  an event that one emits.
- **An event sent with `zeno.emit` is queued like any other.** The plugin that sent it has finished its
  handler, and its watches have run, before anybody hears it.
- **A plugin that loads again begins nothing more in its old state.** The events still queued for that
  state go to the new one.
- **Input goes first.** The keyboard's actions, a prompt's answers and a prompt's previews are taken
  before anything else a state has queued, and one thread takes nothing but input.

The pool has half as many threads as the machine has cores, at least 2 and at most 4, and the one for
input. `[plugins] threads` sets the first number, from 1 to 64, and a change to it applies at once
without loading a plugin again. With 50 states, 2, 4 and 8 threads gave the same median wait.

**One thread decides and the pool runs.** The daemon has no async runtime, and this adds none. The
thread named `plugins`, which this document calls the worker, owns the `Runtime`, which knows the
loaded plugins, what each registered and which timers are due. It takes a message from its channel,
works out which plugins it concerns, and gives each one's `Instance` some `Work` through the `Crew`
trait. An `Instance` is one Lua state and everything that belongs to it alone, and `Work` is what one
state does without stopping, such as one event through all of its listeners. A piece of work leaves
what it wants done outside its state in an outbox, which the worker carries out.

`Crew` has two implementations. `Inline`, in `zeno-lua`, runs each piece where it is given, which is
what `zeno plugin test` uses, so a plugin's own tests always see one order. `Pool`, in
`crates/zeno-daemon/src/plugins/pool.rs`, is the daemon's. Which state runs next is decided in
`schedule.rs` beside it, which holds no threads and is tested without any.

`Shared` holds `plugins: Plugins`, a handle with the senders and the `Wanted` set as an atomic bitmask.
There are two senders into the `plugins` thread. An observation travels on a bounded channel that may
drop (section 4.4). Everything else travels on an unbounded one, and the thread takes from that one
first.

Two rules keep this from deadlocking, and both are checkable in review:

- **No lock is held while Lua runs.** `Host::world` takes the session lock, copies, and releases.
  `Host::call` only pushes onto a queue.
- **No thread waits on a plugin while holding the session or messages lock.** A request that
  needs an answer from Lua (`RunAction`, `RunCommand`, `Ask`) returns a new `Handled::Plugin`
  variant from `Session::handle`, the way `Handled::Read` already lets go of the lock part way,
  and waits on the reply channel after the lock is released, for at most 30 s. After 30 s the
  caller is answered "still running" with exit status 75. The handler is not cancelled: it runs to
  its own budget and its outcome is logged as `plugin.action` or `plugin.command`.

### 4.4 Where observations come from

The daemon derives Lua pane events from the records it publishes to API clients. A local change
compares the new record with the previously published record. A linked update compares the same
two records in the mirror. Lua runs on its worker without holding either producer's lock. With no
pane listeners, the daemon skips the comparison.

A report can change both facts and session. Its events go into the queue as one batch after the
daemon has applied the report. In a local facts batch, listeners and watches read the reported
facts and whether the agent was compacting while that pane is open in the same context, harness,
and directory. Listener filters and the other pane fields use the current record. For a linked
change, listeners and watches read the published pane record through the
end of its batch. The observer uses that record's harness and directory to resolve both whether
the plugin runs and what `pane:config()` returns. A linked close removes the pane from that
batch's open panes and carries the closed record in `last`. The event table gives its kind,
time, subject and the fields for that kind. For example, `pane.facts` gives `changed`, the names
of the facts that changed. A listener reads their values from the pane.

`pane.changed` lists the top-level fields that changed, with `title` and `last_input_at_ms`
kept quiet. Narrower events fire once per batch when their fields change. A `pane.session`
event gives `from` and `to` as session IDs and gives `change` when the context starts over.
The pane record's `context_generation` distinguishes a clear or compaction within the same
session and can guard an intent.

`pane.closed` carries the last published pane record under `last`. The event gives `reason`
as `exited` or `requested`, and `by` when the closer is known. A linked daemon speaking API
0.14 or later sends those fields and includes its most recent 256 closes when the link catches
up. The fields are absent when the owner supplied no close record. A daemon that stops sends no
`pane.closed` for the panes it runs, since its next run brings them back. Until it has gone,
`zeno.pane.lifecycle(id)` answers `closed` for them.

`pane.type_event` tells what the type of a pane says of it (`docs/pane-types.md`, section 8). When the
type tells of an event, `event` is its name and `value` holds its fields. When one of the pane's
fields changes, `field` is that field's name, and its value is left for `zeno.pane.get` to read.
`revision` is the pane's as it was then. Several changes to one field in quick succession can arrive
as one.

`pane.forgotten` means the pane cannot be reopened. Listen with `scope = "all"` to include
linked panes. The feed also delivers this event if a refreshed snapshot shows that the owner
no longer holds a pane the feed remembered. Use `zeno.pane.lifecycle(id)` after a resync or
handoff. It returns `open`, `closed` while the pane is reopenable, and `unknown` when the
snapshot holds neither. A disconnected machine's panes reflect the last state its daemon sent.
`zeno.pane.reopenable()` lists every closed pane that can still be reopened.

**A full queue.** `try_send` fails when the worker is 4096 observations behind. `observe` then sets
an atomic `gap` flag, drops the observation and logs `plugin.observations.dropped`, because the
session lock must never wait on Lua. `effects::Reports` drops the same way, but its senders send
again; nothing sends an observation again. So the worker, on finding the flag set, clears it,
delivers the observations that were queued at that moment and no more, and then delivers one
`resync` observation to every plugin. Counting the queue once bounds the wait: producers that keep
filling it cannot put `resync` off. A resync reruns watches from the current records. Compaction
names each operation for its pane and context generation. The watch reads that generation from
the pane, so a missed `pane.session` cannot tie the current context to an earlier operation.
Before delivering `resync`, the runtime drops store entries, timers and records for panes that
are neither open nor reopenable, which is what a missed `pane.forgotten` would have done.

A `resync` repairs what a snapshot holds: each pane's state, facts and context generation
(`zeno.panes()`), each group and its members (`zeno.groups()`), and what members hold unread
(`zeno.holding()`). It cannot give back a dropped `msg.posted`, whose body no snapshot keeps: a
plugin that acts on what a message says misses that message.

`intent.ended` and a prompt's answer cannot be rebuilt from a snapshot. They do not use that queue:
they arrive as `ToWorker::Completed` on the unbounded channel, whose length is bounded by what a
plugin may have in flight (section 6.2). A local `msg.answered` goes through the bounded
observation feed instead: when the feed is full it is dropped there, and the worker recovers it by
asking for unmarked answers again after a `resync`.

`emit` is called per accepted change, not per output chunk. The finest-grained thing a plugin can
observe is a change to a pane's record or facts. No primitive hands Lua pane output, and none will.

Messaging has its own lock and its own publish path. Its changes are observed from
`Messages::appended` in `daemon/messages/mod.rs`, which every change to the messaging log passes:
a post, a read cursor moving, an entry replicated from another machine. The rule is the same:
build, `try_send`, return. A change to a member's wake state that does not append to the log is
observed where the doorbell sets it.

### 4.5 Where intents go

A handler's call only binds an intent to its operation and queues it. A second thread, `verbs`,
carries intents out, so Lua never waits on a lock, on the typist or on another machine, and a slow
intent delays no listener and no timer (`crates/zeno-daemon/src/verbs/`).

| Intent | Carried out through | Lock |
|---|---|---|
| `Compact`, `Clear`, `TypeWhenReady` | The pane's queue in the session, as a CLI request is. | The session lock, for the call. The typing itself happens later, on the doorbell thread. |
| `CloseOrphan` | `Session::close_with_parent`. | The session lock. |
| `Post`, `TellMaker`, `TellPerson`, `WakeAgain` | `messages::plugin_posts`, split in two: storing the message and ringing, and telling the other machines that keep a copy. | The messages lock, for the first part only. Never the session lock: `compact_nudges.rs` records why a post stays off the report path. |
| Any intent whose pane or member another machine runs | A try sent over the link as `PeerFrame.verb_try` (section 17.1). | None while it waits. |

Storing a message and telling each machine that keeps a copy are separate. `verbs` stores the
message and rings, which is local, and the intent is `done` then. The telling of each other machine
is queued to that machine's `plugin-carry-<machine>` thread, which keeps one machine's messages in
order. A copy that could not be told is caught up by the replication that already runs when a link
comes back. A post whose group another machine keeps is asked of that machine on the same thread,
under the use's id, and ends when it answers.

The daemon binds the operation and writes the binding to its journal before it sends the try, and
the daemon that acts writes its record of the use before each step it takes
([`contracts.md`](contracts.md), section 4.4; `docs/architecture.md`, extensibility). A try for
another machine is answered with `PeerFrame.verb_admitted` when it is taken up there, and with
`PeerFrame.verb_ended` when it ends, which may be many minutes later for a compaction. A try that could not be sent waits for the link and is sent when it
returns; one still unsent at its deadline ends `gave_up` with `unreachable`, since it did not run.
A try that was sent and never answered ends `unknown` with `no_answer` at its deadline, since it
may have run. The daemon that carries a try out for another machine skips the rate limits and the
cap below, which the plugin's own daemon applied, and never sends it on to a third.

Each request carries a `Cause` naming the plugin, so the events it causes are attributed in the API
and the run log. `Cause` in `daemon/api/hub.rs` gains `plugin: Option<PluginId>`.

Every guard is checked by the daemon that owns the subject, under its lock, against the state as it
is then. Section 6.2 lists them.

A plugin may have 256 intents in flight. `Host::call` refuses the next with `queue_full`. The
bindings belong to the daemon, not to a Lua state, so a reload keeps them, and so does a restart:
the daemon that starts next ends what was queued `gave_up` with `restarted`, ends a line that was
marked started `unknown` with `interrupted`, and tells the plugin each with `intent.ended`.

`Host::publish` has the same shape. It checks the caps, queues and returns. A record or an event
goes to the API hub's queue. A decoration changes the pane's record under the session
lock, without a completion. An event one plugin emits reaches the others as an
observation queued behind the handler that is running, never as a nested call.

## 5. The plugin model

### 5.1 What a plugin is

A plugin is a directory:

```
compaction/
  plugin.toml      what it is, read without running any code
  init.lua         runs once at load; registers listeners, timers, actions, commands
  lib/*.lua        optional; reached with require("lib.name")
  panes/*.lua      optional; each defines a pane type (section 5.4)
  panes/*.toml     the same for a type whose code is a program in any language
  tests/*.lua      optional; run by `zeno plugin test`
```

```toml
# plugin.toml
name = "compaction"            # [a-z][a-z0-9_]{0,31}; the plugin's id everywhere
version = "1.0.0"
api = "0.3"                    # the lowest plugin API version it runs on
summary = "Compacts an agent's context past a threshold, and nudges it to compact itself."

[settings]                     # the keys it reads from [plugins.compaction], with defaults
compact_at = { type = "percent", optional = true }
nudge_at = { type = "percent", optional = true }
```

`plugin.toml` is data, like a harness directory's `manifest.toml`: `zeno plugin list`, the version
check and the settings check all read it without starting a VM. `[settings]` is what lets
`config.toml` keep refusing unknown keys inside `[plugins.<name>]` (section 13). A setting read only
from `zeno.config` rather than `pane:config()` may declare `scope = "root"` (the default is
`"pane"`), and Zeno refuses it per harness, per `[[directory]]`, and via `zeno plugin set --pane`
with a message naming `[plugins.<name>] <key>`.

The directory is called by the plugin's name, since the app pushes each plugin under its
directory's name (section 10.2). A daemon, `zeno plugin check` and a package's check all refuse
`model-compaction/` holding `name = "model_compaction"`, with the one function
`plugin_manifest::check_directory_name`.

The user's `init.lua` beside `config.toml` is a plugin too, with the fixed id `user`, no
`plugin.toml`, API version "whatever this daemon has", and no declared settings.

### 5.2 Layering

Plugins come from four sources, and a later source's plugin replaces an earlier one of the same
name, whole:

1. `builtin`: `plugins/<name>/` inside the daemon's data directory (`Data::locate`).
2. `package`: `plugins/<name>/` in an installed package (`package-fetching-and-pinning`).
3. `local`: `~/.zeno/plugins/<name>/` on the machine the app runs on.
4. `user`: `init.lua`. It cannot share a name with another plugin, so it replaces nothing.

A `package` plugin replaces a `builtin` one only when the package's `replaces` in `config.toml`
lists its name; otherwise it is not loaded, the built-in plugin runs, and `zeno plugin list`
says what to add. The same holds for a command: a package plugin's command takes a name a built-in
plugin's command has only when `replaces` lists that name. A `local` plugin, the person's own,
replaces either without being listed.

Handlers run in this order too. `zeno plugin list` says which source each plugin came from and
which one it shadows.

A fifth source, `ephemeral`, is code a daemon is given while it runs: `zeno lua --watch` loads a
chunk as a plugin kept in memory only (section 5.3). It replaces nothing and nothing replaces it.
A load is refused when a plugin of any source has its name, and a push that brings a plugin of
that name stops the ephemeral one. Its handlers run last.

To replace a built-in plugin for some panes and not others, turn it off for them and write the
replacement. Every plugin has one setting it did not declare, `enabled`, which resolves per pane
like any other (section 13). A plugin never receives a pane-subject observation or a pane-scoped
timer for a pane where its `enabled` resolves to `false`. So:

```toml
[[directory]]
path = "~/src/big-repo"
plugins.compaction.enabled = false
```

```lua
-- ~/.zeno/init.lua: this model, idle 55 minutes, over 400k tokens: compact.
zeno.every("1m", function()
  for _, pane in ipairs(zeno.panes{ directory = "~/src/big-repo" }) do
    local f = pane.facts
    if pane.state == "idle" and f.model == "opus" and (f.context_tokens or 0) > 400000
       and pane.state_since_ms
       and zeno.now_ms() - pane.state_since_ms > 55 * 60 * 1000 then
      pane:compact{ expect = pane:expect("session"), unless = { "pending" } }
    end
  end
end)
```

### 5.3 Lifecycle

**Load.** The runtime reads `plugin.toml`, refuses a plugin whose `api` is above the daemon's
(section 10.3), creates the state, restores the plugin's store, and runs `init.lua` under the load
budget. Registration (`zeno.on`, `zeno.action`, `zeno.command`, `zeno.every`) is allowed
during load and refused afterwards with an error, except `zeno.after` and `zeno.schedule`,
which handlers call. A plugin whose `init.lua` raises is not loaded, and its previous version, if
one was running, is gone too: we do not keep old code running under a new file.

**Reload.** A changed file, a changed setting, or `zeno plugin reload` unloads the plugin and
loads it again. The store survives. In-memory timers, decorations and non-persisted records do not;
`init.lua` declares them again. Durable timers survive.

**Disable.** `[plugins.<name>] enabled = false` at the root, `zeno plugin disable <name>` until
the daemon restarts, or the circuit breaker.

**`--no-scripts`.** `zeno-daemon --no-scripts`, or `ZENO_NO_SCRIPTS=1` in the daemon's
environment, loads `builtin` plugins only. It is for a broken `init.lua`: the shipped behavior
keeps working while the user's code is out of the way. A running daemon gets the same effect from
`zeno plugin disable --all-user`.

**Ephemeral.** `zeno lua --watch` loads a chunk as an `ephemeral` plugin: the chunk is its
`init.lua`, so it registers listeners, timers, watches, actions and commands under the limits
every plugin has. Nothing about it is written to disk: it has no store file, its durable timers end
with it, and a handoff does not carry it, so the daemon that takes over starts without it. A push,
`zeno plugin disable` of another plugin and a reload leave it running. It ends when
`zeno plugin stop <name>` or `zeno plugin disable --all-user` names it, when the pane it is
tied to is closed for good (or closed at all, if an older far daemon does not report forgetting),
when its time to live passes, or with its daemon. `disable`, `enable`
and `forget` refuse its name and say to stop it. A daemon runs at most 16.

`zeno lua` decides what ends a watcher from where it runs. Run in
a pane without `--detached`, the watcher is tied to that pane and has no time to live unless
`--ttl` gives one. `--until-pane-closed <pane>` ties it to another pane. Detached or outside any
pane, the command is refused until `--ttl <time>`, `--until-pane-closed <pane>` or `--no-ttl` says
how long it runs.

**Run once.** `zeno lua` without `--watch` runs a chunk once and answers with what it printed
and its first return value, as JSON. The chunk runs as an action's handler does: registration
raises, and a verb called with `await = true` and a `zeno.exec` with no `on_exit` suspend it
until they end. It gets a handler's CPU and memory budgets, 1 MiB of printed text, and a wall-clock
timeout of 30 seconds unless `--timeout` gives another, 300 seconds at most. At the timeout, or
when the caller's connection closes, the daemon ends the chunk and the process it waits on. It
runs as a plugin of its own that no list shows and that is gone when the chunk ends, so one run
shares nothing with the next.

### 5.4 Pane types

Since Lua API 0.14, a file in a plugin's `panes/` defines a type of pane (`docs/pane-types.md`, section 4).
`files/panes/viewer.lua` is the type `files.viewer`. Files in directories below `panes/` define nothing and
are there to be required. A person's own types go in the `panes/` beside `config.toml` and are named
`user.<file>`. In `zeno.pane.new`, `view:open_pane` and `t.open_type` a dot in front stands for the plugin that asks:
`type = ".viewer"` is `files.viewer` in the plugin `files`. A plugin with a type needs no `init.lua`.
`zeno docs pane-type-guide` builds a file browser step by step, for somebody writing a first type.

**A `.toml` in place of the `.lua` has a program power the type**, in any language (`zeno docs pane-programs`).
Zeno reads what the type declares from that file and runs nothing to do so. A type has a file of one
kind: with both, it is refused.

**The file returns one table and does nothing else.** It runs in a Lua state of its own, where `init.lua` does
not run, under the budgets of a load. It may `require` the plugin's other files, read `zeno.config`, and log.
Anything else it asks of Zeno raises, because the file runs once to read what the type declares and
again for every pane.

**Types are read after their plugin has loaded**, on the threads that run the plugins. A type can therefore be
missing for a moment after a push, and `zeno pane new --type` then says that the plugins are still loading.
A pane that a restart brought back waits for its type and says nothing meanwhile.

A mistake in one file stops that type alone. The log has it as `plugin.pane_type.refused` with the file and
the line, `zeno plugin status` lists it among the recent errors, and a pane of that type says it. Until
the file is right again, open panes keep what they hold and the keys that the type last declared, so those
keys do not fall through to the shell. When the plugin is off, does not load or is gone, its types go
with it, and the keys are the shell's again.

`content` is `"shell"` for a terminal, `"rows"` for rows that the type draws and `"web"` for a page that it
writes, as `zeno canvas write` does.

**A pane opens on the machine its files are on.** When whoever opens it names no machine, that is the one
machine that all its `file` arguments are on, so its programs work beside them. A pane with no files, or
with files on several machines, opens where a shell would. `run_on = "workstation"` in the type's table opens its
panes on the person's own machine instead, for a type that needs a program installed only there. This holds
for `view:open_pane`, `zeno.pane.new`, the API and `zeno pane new --type`. A helper opens on its parent's
machine all the same.

**`drop(view, files, target)` takes files that a person drops on the pane**, from the Finder or out of another pane.
Each is a file, `{ daemon, path }`, on the machine it was dragged from. Nothing has been copied, so a type that wants a
file somewhere else copies it:

```lua
drop = function(view, files, target)
  local into = target and target.directory and target.file or view.fields.root
  view:task("copy", function()
    local copied = zeno.fs.copy(files, into)
    if not copied.ok then view:fail(copied.error) end
  end)
end,
```

In a pane of rows `target` is the item under the pointer, as its source gives it, and nil anywhere else. In a shell and
over a page it is always nil. `drop` is a handler, so it may not wait itself.

A shell whose type has no `drop` gets the paths typed, as a shell of no type does, and a pane of rows without one takes
no files. A page whose type has no `drop` gets the files itself, as in a browser. While a type with a `drop` is stopped, starting or behind with its input, a drop is refused and the person is
told why. When no plugin provides the type any more, or its plugin is off, a shell gets the paths typed again.

#### What a type does in its pane

**Each pane whose type has code or fields has a Lua state of its own**, made when the pane opens and ended when
it closes, when its plugin is loaded again, and when the type's file changes. Two panes of one type share the
plugin's store and nothing else. `view` is the first argument of every function of the type:

| | |
|---|---|
| `view.fields` | What the pane saves, by the names and types that `fields` declares. Reading or setting another name raises. A value read from it is read-only, so a list is assigned whole, and any function that takes a table takes it. Setting nil puts the default back. |
| `view.scratch` | A table for anything that can be made again. |
| `view.focus` | The id of the piece that has the keys. |
| `view.pane`, `view.size` | The pane's id, and its `cols` and `rows`. |
| `view:emit(name, value)` | Sends one of the type's `events`, whose value is checked against what it declares. |
| `view:open_pane{ type, args, split }` | Opens a pane beside this one and returns its id at once. It takes what `zeno.pane.new` does, except `operation`, and splits to the right unless told otherwise. Until the pane is there `zeno.pane(id)` has only `pane` and `opening = true`, and it is nil when the pane could not be made. |
| `view:act(command)` | Moves a list of a pane that holds rows, as a key would: `"down"` or `"files.down"`. |
| `view:close()` | Closes the pane. |
| `view:load(name, fn)`, `view:task(name, fn)` | Starts work that may wait, and returns at once. `view:cancel(name)` drops it. |
| `view.caller` | In a method, the id of the pane it was called from, or nil when that was no pane. Nil elsewhere. |
| `view:fail(message)` | Ends the handler and tells the person why, until the next key. In a method it tells the caller. It is not a fault of the type. |

`open(view, args)` runs first. The fields hold what the pane saved, or their defaults in a new pane. A saved value
that no longer fits its field goes back to the default, and `plugin.pane.fields_dropped` in the log names it. A
function in `keys` runs when its key is pressed. After any of them `changed[field](view)` runs for each field
that has a new value, but not for what `open` set, and again for what `changed` itself set, up to eight times.
`resized(view)` runs once
`view.size` has a new value. While a divider is dragged only the newest size waits, and it does not run for the
size at `open`. After any handler `title(view)` gives the pane's title. It may read and not change anything.

**`run` is the first command of the pane's shell**, such as `run = "lazygit"`. When it ends, the shell is there.
It may be a function of the arguments that returns the line. That function may do what the file itself may, runs
before the shell starts, and makes no pane if it fails. A command that the caller gives replaces it, and neither
runs again when a pane is brought back.

**A handler and all that follows from it are kept or undone together.** What it sends goes out only once it has
ended well: its events, `zeno.emit`, records, tags, decorations, and every verb. If any of it raises, the
fields, the focus and the entries of `scratch` go back to what they were, and nothing is sent. The plugin's store,
the log, a program that was started, and a table inside `scratch` that was changed in place are not undone.

So a verb called in a pane returns only its `operation`. The daemon has not seen the call yet, so reading
`submission` or `outcome` raises and says so. An operation's name belongs to the pane: two panes of a type may
use the same one, and `intent.ended` tells each only of its own calls.

**What a pane listens for, times and starts ends with it.** `open` may call `zeno.on`, and any of the type's
functions may call `zeno.after`, `zeno.every`, and `zeno.exec` and `zeno.spawn` with callbacks. Those functions are
handlers like the others, so `changed` and `title` follow them, and one that fails is undone and said in the pane. A
pane runs two of its programs from `zeno.exec` at a time. `zeno.emit` reaches `init.lua` and the plugin's other
panes, and not the pane that sent it. `init.lua` runs once for the plugin, so what holds for as long as the plugin runs
belongs there and raises in a pane: `zeno.action`, `zeno.command`, `zeno.link_rule`, `zeno.group_defaults`,
`zeno.schedule`, `zeno.watch`, `zeno.ui.overlay` and a post's `track_reply`.

A change of the plugin's settings loads it again, its panes too, unless its `init.lua` listens for
`config.changed`. Its types may then listen for it as well, and must if they keep something made from a setting.

**Only a load, a task or a method may wait.** These calls wait there, and raise in any other function of the
type: `zeno.exec` without `on_exit`, `zeno.spawn` with `await = true`, a verb with `await = true`,
`zeno.fs.read`, `write` and `stat`, a question of `zeno.ui`, and what asks the app or a group's log, such as
`zeno.pane.read` and `zeno.canvas.screenshot`. `zeno.pane.describe`, `get` and `items` wait for a pane on another
machine, and `items` also for a list of files or of a program. Of this daemon's own panes the rest is in its memory, so
any function may read it: what the type declares, its fields, and the items of a `zeno.list`.

```lua
keys = {
  ["s"] = function(view)
    view:task("stage", function()
      local ran = zeno.exec({ "git", "add", "--", view.fields.path }, { cwd = view.fields.repo })
      if not ran.ok then view:fail("git: " .. ran.error) end
      view:emit("staged", { path = view.fields.path })
    end)
  end,
}
```

- **A load drops the one of its name that is running**, and the program that one waited for is ended. Use it to
  fetch what the pane shows. **A task waits its turn** behind the others of its name, however they end. Use it to
  do what the person asked for. The two share their names. `fn` gets no arguments.
- **Each stretch between two waits is kept or undone by itself**, and `changed` and `title` follow each. The other
  functions of the type run while it waits, so read `view.fields` again afterwards.
- Eight may wait at a time, and a pane may hold 100 loads and tasks. File calls are made one at a time, and a
  canceled read keeps its turn until the disk has answered. After 5 s the pane says which file it waits for.
- A load or a task that a key started may ask the person, and so may what it starts. The
  question is shown over the pane.
- A load, a task or a method has the CPU of one handler between two waits, and 1 s over all of them.
- When the code stops, all of them end. After a handoff that failed they go on: a program that was waited for has
  ended with the reason `handoff`.

**A method answers whoever called it.** `methods[name].run(view, args)` gets arguments that were checked against
`args`, and returns plain data of at most 64 KiB. It may wait. How it fails says what the caller may do next:

| How it ends | The call ends |
|---|---|
| It returns | `done`, with what it returned |
| `view:fail(message)` | `refused` with the message: nothing happened, and asking again is safe |
| `view:fail` after a program or a write that timed out or whose end is unknown | `unknown`. `view:fail(message, { nothing_happened = true })` says that it is `refused` all the same |
| It raises before it has waited | `refused` |
| It raises later, is canceled while it waits, or its code stops | `unknown`: part of it may have happened |

A caller that stops waiting does not end the method. Asking again with the same `operation` gives its answer.

**A failure is said in the pane.** One in a load or a task, and one in a key's function shows until the next key. If `open` fails, by
`view:fail` too, the type stops at once, because its fields may be half set. A function that keeps failing is turned
off by the circuit breaker (section 7.3) and the others run on. `changed` and `title` have breakers of their own.
Both stay on screen until the code starts again. The budgets of section 7.2 hold for each pane by itself, and a
pane's fields may take 64 KiB as JSON.

#### A type that draws rows

**With `content = "rows"`, `draw(view)` returns what the pane shows**, as pieces from top to bottom. This one
goes through the directories of a machine:

```lua
local ui = require("zeno.ui")

local function open_directory(view)
  view.scratch.entries = zeno.fs.open_list(view.fields.directory)
end

return {
  content = "rows",
  args = { directory = "file" },
  fields = {
    directory = { type = "file" },
    selected = { type = "file", optional = true },
    filter = { type = "string", default = "" },
  },
  open = function(view, args)
    view.fields.directory = view.fields.directory or args.directory
    open_directory(view)
  end,
  changed = { directory = open_directory },
  title = function(view) return ui.printable(view.fields.directory.path) end,
  draw = function(view)
    return {
      ui.line({ { ui.printable(view.fields.directory.path), bold = true } }),
      ui.list({
        id = "entries",
        source = view.scratch.entries,
        selected = "selected",
        filter = "filter",
        row = function(entry)
          local bytes = view.size.cols >= 40 and entry.file.size_bytes
          return {
            { ui.printable(entry.name), fg = entry.directory and "blue" },
            right = bytes and { { bytes .. " B", dim = true } },
            file = entry.file,
          }
        end,
      }),
    }
  end,
  keys = {
    enter = function(view)
      local entry = view.scratch.entries:get(view.fields.selected)
      if entry and entry.directory then
        view.fields.directory, view.fields.selected = entry.file, nil
      end
    end,
    backspace = function(view)
      local left = view.fields.directory
      view.fields.directory, view.fields.selected = zeno.fs.parent(left) or left, left
    end,
  },
}
```

**`draw` runs after every handler, and when a list has something new.** So a handler only sets fields and fills
lists, and never says what to draw again. `draw` and `row` may read `view` and keep what they worked out in
`view.scratch`, and change nothing else and start no program or timer. An entry of what `draw` returns that is `nil` or `false` is skipped.

**A narrow pane shows less when `draw` and `row` look at `view.size`.** They run again when the pane gets a new size,
so this example shows the size of each file only while the pane has 40 columns or more.

| Piece | What it shows |
|---|---|
| `ui.line(row)` | One row. |
| `ui.input{ id, field, prompt, submit, cancel }` | One line of text that a person edits, bound to a `string` field. Return calls `submit(view, text)` and Esc `cancel(view)`. |
| `ui.list{ id, source, row, ... }` | A row for each item of a list. It scrolls, and answers to the wheel and to clicks. |

**A row is a list of parts, and each part is a table with its text first**: `{ { "M ", fg = "yellow" }, { path } }`.
A part takes `fg`, `bg`, `bold`, `dim`, `link` and `file`. A color is one of the theme's, such as `"red"` or
`"bright_red"`, or a hex value. The row itself takes `file` and `link` for what all of it stands for, and `left`
and `right`, each a list of parts that stay at that edge. Any of these may be `false`, as in the example, and is then
left out. A part of a row that is `nil` or `false` is empty, so the parts after it keep their columns.

**A row too long for the pane loses its end.** With `cut = "start"` it loses its beginning instead and shows `…` there,
which suits a path: `ui.line({ { path }, cut = "start" })`. In a list with `wrap = true` it goes on below, after the
width of its `left`, so a line's number there has the text beside it and nothing under it:
`{ left = { { "  12 ", dim = true } }, { line.text } }`.

**Rows and titles leave out control characters**, so a file named `new<line break>line.txt` would read
`newline.txt`. `ui.printable(text)` writes each one out, such as a line break as `\n`. Use it only for what is shown, and
keep the name as it is for what opens the file.

**A row with a `file` can be dragged by the mouse**: onto another pane, which takes it as it takes a file from the
Finder, or to the Finder, which copies it from whatever machine it is on. The `file` has to be the row's own and not
only a part's. On such a row a plain drag no longer selects text. A drag with a modifier held, such as Shift, still
does, and so does one that starts with a second click.

| Option of `ui.list` | |
|---|---|
| `id` | A name of its own in the pane. |
| `source` | What `zeno.list`, `zeno.fs.open_list` or `zeno.fs.open_lines` returned. Each list of a pane needs one of its own. |
| `row` | `row(item)` returns the row of an item. It runs only for items on screen. |
| `selected` | The field with the key of the selected item. It has no value while the list is empty, so it is `optional` or has a `default`. Without this option the list only scrolls. |
| `filter` | The `string` field that `/` edits. The list shows the items that match it. |
| `top` | The field with the key of the first item on screen. |
| `follow` | The `bool` field that keeps the list at its end while it is true. |
| `height` | How many rows it has. Lists without one share what is left. |
| `wrap` | `true` wraps long rows, each under its own text when the row has a `left`. |
| `columns` | Lines up the parts of the rows, one to a column: `{ { width = 6 }, { min = 20 }, { width = 12, drop = 1 } }`. A column takes `width` or `min`, and `drop`, `align` and `cut` (`docs/pane-types.md`, section 5.1). Rows with columns do not wrap. |
| `empty` | What an empty list says. |

**A list and its fields follow each other.** When the person moves, the list sets the field and `changed` runs for
it. When a handler sets the field, the list moves there. When it names an item that is gone or filtered out, the
list selects the one that took its place. Nil selects the first. When a list selects its first item after `open`, `changed` runs for that too, though not before the
first `draw`.

**`zeno.list{ key, text, max_items }` is a list that the type fills**, from any function that may change the pane:

```lua
view.scratch.prs = zeno.list({ key = "number", text = "title" })
view.scratch.prs:set(zeno.json.decode(ran.stdout))
```

`key` names the part of an item that tells it from the others, and without one items are numbered from 1 as they
arrive. Two items with one key are refused. `text` names what a filter searches, which is otherwise the key. Past
`max_items` the oldest go. It says that it loads until the first `:set(items)`, which replaces what it holds, or `:append(items)`, which adds to it. All such lists of a
pane hold at most 64 MiB together, which `pane_lists_mib` under `[plugins]` sets, and none of it counts as the
plugin's memory. One call gives no more than that either, also to a list with `max_items`. What `draw` returns may
take 16 MiB, and so may the rows on screen, and the pieces that one function makes. A pane has 64 lists at most.

**`source:get(key)` returns the item with that key**, and never waits. On a list of files it looks among the items
that the pane holds now, which are those around the screen, and returns nil for any other.

**`source:items(from, count)` returns some of the items that the filter leaves**, from position `from`, which is 1
without one, and at most `count` of them, which is 100 without one and never more than 512. A list from `zeno.list`
answers at once, in any function. A list of files may have to read them from its machine, so there it waits, and only a
load, a task or a method may call it. If the read fails it returns nil and a message.

**A program can print straight into a list.** `zeno.spawn(argv, { into = list })` adds each line to a `zeno.list` as an
item `{ text = line }`. The text is what the program printed, so have one that would color its output leave that out. No
line is lost: a program that prints faster than the list takes the lines waits. The list may not have a `key`, since a
program may print a line twice. When the pane's lists are full the program is stopped and the pane says so, which
`max_items` avoids by letting the oldest lines go.

**Every list has keys of its own**: the arrows, `j`, `k`, `g`, `G`, ⌃D, ⌃U, page up and down, `/` to filter, and Tab
to go to the next list or input. In `keys` a value is a function or a list's command, such as `"down"` for the list
that has the keys and `"files.down"` for one by its id. The commands are `down`, `up`, `top`, `bottom`,
`page_down`, `page_up`, `half_page_down` and `half_page_up`. While an input or a filter has the keys, letters go
there. A handler gives the keys to a piece by setting `view.focus` to its id, and may do so before `draw` has
returned that piece. The handler fails when `draw` then does not return it.

**A mistake in a piece is an error at the line that made it**, and one in `row` names the list and the item's key.
`draw` and `row` share one circuit breaker. When it opens, the type stops: the pane keeps its last rows and says why
until its code starts again. A handler that fails takes back what it put in the type's lists too.

#### A type on a page

**With `content = "web"` the type writes its page with `zeno.canvas.write(view.pane, document)`**, which takes any
document a canvas takes. This one shows a server that somebody else runs, and its method sends it to another path:

```lua
return {
  content = "web",
  args = { url = "string" },
  fields = { url = { type = "string", default = "" } },
  open = function(view, args)
    if view.fields.url == "" then view.fields.url = args.url end
    if not zeno.pane(view.pane).canvas then
      zeno.canvas.write(view.pane, { kind = "url", url = view.fields.url })
    end
  end,
  title = function(view) return view.fields.url end,
  methods = {
    go = { args = { path = "string" }, run = function(view, args)
      local url = view.fields.url:match("^%a+://[^/]+") .. args.path
      local written = zeno.canvas.write(view.pane, { kind = "url", url = url, await = true })
      if written.outcome ~= "done" then view:fail("The page was not changed.") end
    end },
  },
}
```

- **The pane is empty until the first write.** `zeno.pane(view.pane).canvas` is nil until then, so `open` can tell a new
  pane from one that a restart brought back with its page. `zeno canvas read` and `screenshot` refuse an empty pane.
- **`daemon` in a document says which machine a `url` with `localhost` is on**, by the identity that a file carries.
  Pass it when the server runs where a directory is: `daemon = view.fields.directory.daemon`. Without it, that is the
  machine of the pane.
- **The page stays up while the type's code stops, starts again or fails.** A write that is refused leaves it too. The
  pane's header says what went wrong, as it shows `view:fail`. In a pane with nothing written yet its middle says it too.
- **A type on a page has no `draw` and no `run`**, which are for rows and a shell. It has no `resized` and its
  `view.size` is nil, since a page is told its own size and has no columns.
- Such a pane is made from its type by `zeno pane new --type`, `zeno.pane.new`, `view:open_pane` and the API. It runs no
  program, so it takes no directory, command, first prompt or parent.
- **The type's `keys` come before the page**, after Zeno's own chords and the address strip's. Bind chords and not
  letters, as over a shell: a letter that the type takes cannot be typed into a field of the page, nor complete an
  accent there. The address field keeps what is typed into it.
- The page itself cannot call the type's methods.

## HTML canvas events

Lua API 0.8 adds `zeno.canvas.emit(pane, event, data)` to update an open HTML page. Pass a pane
record, ID or callsign. The daemon sends the event to the app showing the canvas, even when
the canvas is on a linked daemon. This call leaves the document and the plugin's operation
journal untouched.

```lua
local sent, reason = zeno.canvas.emit("sage", "line", { text = "Build finished." })
```

The name takes 1 to 128 UTF-8 bytes. The data takes up to 64 KiB of JSON and may be a Lua table,
string, number, boolean or nil. A missing value or nil reaches JavaScript as `null`. A successful
call returns `true` when an attached app queues the event. A refusal returns `nil, reason`.
Malformed Lua arguments raise an error. Use [`window.zeno.on`](cli/canvas.md#windowzeno-a-page-that-reaches-zeno)
to receive events in a page under `canvas_policy = "unrestricted"`.

In an offline plugin test, make an HTML canvas with
`t.pane{ callsign = "sage", canvas = { kind = "html" } }`. After running the plugin, read the
captured events in order with `t.canvas_events()`. Each record contains `pane` (the ID), `name`
and `data`. JSON null appears as `t.null`.

`zeno.canvas.screenshot(pane)` takes a PNG of a canvas this daemon runs, as the Zeno window
drawing it shows it: the part in view, at the display's pixel scale. Pass a pane record, ID or
callsign. It returns `{ png, width_px, height_px }`, where `png` is the file's bytes as a string,
and waits up to 10 seconds for the window, so call it from a handler rather than on every event.

```lua
local shot, reason = zeno.canvas.screenshot("sage")
if shot then
  zeno.log.info("canvas_pictured", { width_px = shot.width_px, height_px = shot.height_px })
end
```

Since Lua API 0.12, `zeno.canvas.screenshot(pane, { full_page = true })` pictures the whole page,
however much of it is out of view.

A refusal returns `nil, reason`: `no_pane` for a pane this daemon does not run, `invalid` for a
pane that is not a canvas, `needs_window` when no Zeno window attached to this daemon can take it,
`cannot` when the window could not (the canvas is hidden or still loading, or the whole page is too
large for one picture) or the picture is more than the plugin's memory (`memory_mib`) holds, and `no_answer` when the window did not answer in
time. An offline plugin test has no window, so the call returns
`nil, "needs_window"` there.

Since Lua API 0.12, `zeno.canvas.scroll(pane, opts)` scrolls a canvas of any kind that this daemon
runs. Give one of two options. `to` is `"top"`, `"bottom"`, a distance from the top in CSS pixels, or
a CSS selector whose first match goes to the top of the view. `by` is how many views to move down, or
up when negative:

```lua
local at, reason = zeno.canvas.scroll("sage", { to = "#results" })
zeno.canvas.scroll("sage", { by = 0.5 })
```

It returns `{ y_css_px, height_css_px, visible_css_px }`: where the view starts now, the page's
height, and how much of it shows at once. A refusal returns `nil, reason`, with the reasons a
screenshot gets. `invalid` also means that `to` and `by` were both given or both missing, `cannot`
that the selector matched nothing, and `no_answer` that the page may have moved. An offline plugin
test returns `nil, "needs_window"`.

Since Lua API 0.11, `zeno.window.screenshot(window_id)` takes a PNG of a whole window on the same
terms: its chrome, terminals and canvases, and the panels and sheets over it. It returns
`{ png, width_px, height_px, width_points, height_points }`. A refusal returns `nil, reason`:
`no_window` for a window that does not exist or is closed, and otherwise `needs_window`, `cannot` or
`no_answer` as above. An offline plugin test returns `nil, "needs_window"`.

## URL and image canvases, and opening a page

Since Lua API 0.10, `zeno.canvas.open` and `zeno.canvas.write` take two more kinds of document:

```lua
zeno.canvas.open{ operation = "preview", kind = "url", url = "http://localhost:5173", beside = "sage" }

local chart = zeno.fs.read("/tmp/chart.png")
if chart then
  zeno.canvas.write("otter", { kind = "image", body = chart.content, image_type = "image/png" })
end
```

`kind = "url"` takes `url`, an `http://` or `https://` address, and no `body`. `kind = "image"`
takes the file's bytes as `body`, and `image_type`: `image/png`, `image/jpeg`, `image/gif`,
`image/webp` or `image/svg+xml`. A field that does not go with the kind, or a missing or unknown
`image_type`, raises an error. Image bytes count toward the 4 MiB a call's options may hold.

The intent ends `policy` for a URL when `open_urls` is `"deny"`, and `invalid` for a URL a canvas
does not load or for bytes that are not the image type they claim. Either kind ends `peer_too_old`
when the canvas belongs on a linked daemon older than protocol 1.28.

`zeno.canvas.reload(pane)`, `zeno.canvas.back(pane)` and `zeno.canvas.forward(pane)` move the page
of a URL canvas on this machine or a linked one. `zeno.open_url(url)` opens a page in the person's
browser, and the window shows a notice naming the plugin.

```lua
local opened, reason = zeno.open_url("http://localhost:8080/report")
if not opened then zeno.log.warn("report_not_opened", { reason = reason }) end
```

All four return `true` once the window has been told, without waiting for the page to load, or
`nil, reason`. Each waits up to 10 seconds for the window, or 12 for a canvas on a linked machine.
While a call waits, none of the plugin's other handlers or timers run; other plugins go on. An action
that makes several such calls to a silent window can outlast the 30 seconds its caller waits.

| Reason | From a canvas step | From `zeno.open_url` |
|---|---|---|
| `no_pane` | no such pane | |
| `cannot` | the pane is not a URL canvas, or `canvas_policy` keeps its page from loading | the `localhost` port could not be forwarded |
| `invalid` | | the URL is not one `zeno open` accepts |
| `policy` | | `open_urls` is `"deny"` |
| `rate_limited` | | more than 4 pages in 10 seconds from this plugin, or 8 from every program together |
| `needs_window` | no Zeno window is attached to the canvas's daemon, or only one too old to do it | the same, for the plugin's daemon |
| `unreachable` | the link to the canvas's machine is down, or the window's connection failed | the window's connection failed |
| `peer_too_old` | the canvas's daemon is older than protocol 1.28 | |
| `no_answer` | the window did not answer, so the page may have moved | the window did not answer, so the page may have opened |

In `zeno.open_url`, `localhost`, `127.0.0.1` and `[::1]` mean the machine the plugin runs on. On an
SSH machine the window forwards the port first, as [`docs/cli/ssh.md`](cli/ssh.md) describes.

In an offline plugin test, give `t.pane` the fixture `canvas = { kind = "url" }` and read the steps
asked for with `t.canvas_steps()`, as `{ pane, step }` records. `t.opened_urls()` reads the URLs
opened. Both are in order.

## 6. Observations and intents

### 6.1 Observations

Replaced by [`contracts.md`](contracts.md), section 5.2.

### 6.2 Intents

Replaced by [`contracts.md`](contracts.md), sections 4 and 5.4.

## 7. Sandbox, budgets and the circuit breaker

### 7.1 What a plugin can reach

Each state is created with only these standard libraries: `base`, `string`, `table`, `math`,
`utf8`, `coroutine`. From `base` we remove `dofile`, `loadfile`, `load` and `collectgarbage`.
`print` writes to the run log as `plugin.print`. There is no `io`, no `debug`, no `package`, and no
`os` except `os.time`, `os.date`, `os.clock` and `os.difftime`, which read the `Clock` so that a
test's fake clock governs them.

`require` is ours. It resolves a dotted name to a `.lua` file inside the plugin's own directory and
refuses anything else, including `..`, an absolute path and a symlink that leaves the directory.
`require("zeno.test")` resolves to the test library, and only under `zeno plugin test`.

`zeno watch` is the CLI condition-monitoring plugin, `zeno.watch` and `zeno.watch_panes`
react to changes inside a Lua plugin, and `zeno lua --watch` runs an ephemeral Lua script.
Use `zeno pane wait` to block a command until a pane matches, or `zeno watch add --pane` to
return and wake a pane by message later.

Plugins can run programs with `zeno.exec` and `zeno.spawn`, watch a local process with
`zeno.proc.watch_pid`, and read, write or inspect local files with `zeno.fs`. These calls go
through the daemon that runs the plugin. Lua's standard libraries keep
blocking process calls off the thread that runs every plugin. Zeno loads only Lua source text.
Each plugin gets a separate state and resource limits for daemon stability and offline testing.

#### Running a program

`zeno.exec(argv, opts?)` takes a nonempty list of strings. Each element becomes one argument.
For shell syntax, pass a shell explicitly. The daemon uses its login-shell environment and lays
`opts.env` over it. It asks the login shell in the background when it starts, so a slow profile
never holds up loading its plugins, and again, waiting for the answer, when it reloads pushed
plugins. A program started before the first answer waits for it. When the shell fails or takes
more than two seconds, programs get the environment the daemon was started with. Either way,
`PATH` gains at its end each of `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin` and Zeno's
own `bin` that exists and is missing from it. On macOS launchd starts the daemon with only
`/usr/bin:/bin:/usr/sbin:/sbin`, and these directories are where a person's terminal finds most
of the rest.

A program that cannot start returns `reason`, such as `not_found`, and an `error` that names it.
For a program looked up on `PATH`, the error also gives the `PATH` searched and, when the file is
there, says that a script's `#!` interpreter may be the missing part.

```lua
zeno.action("revision", { title = "Show Git revision" }, function()
  local ran = zeno.exec({ "git", "rev-parse", "HEAD" }, { cwd = "/path/to/checkout" })
  if ran.ok then return ran.stdout end
  return { exit = 1, stderr = ran.error }
end)
```

Use an absolute path or a daemon-relative path for `cwd`. The following options apply to one call.

| Option | Meaning |
|---|---|
| `cwd` | Working directory, or since 0.14 a file. Defaults to the daemon's current directory. |
| `env` | Map of environment variables to set for this process. |
| `stdin` | Bytes to write to the program's stdin, up to 1 MiB. The daemon closes stdin after writing. |
| `timeout_ms` | Deadline in milliseconds from admission. Defaults to 30,000 and accepts 1 through 300,000. |
| `max_output_bytes` | Bytes retained per stream. Defaults to 1 MiB and accepts 0 through 4 MiB. |
| `match` | Rust byte regex applied to stdout lines, including lines past the output capture limit. As with `zeno.spawn`, a line is matched on its retained prefix, up to 16 KiB here. An invalid pattern is refused before launch. |
| `on_exit` | Function called with the result once an admitted process finishes. |

An action or command that omits `on_exit` suspends its handler until the result arrives. Its
wait shares the limit of eight suspended handlers with prompts and awaited verbs. A listener,
timer or other handler that cannot suspend must pass `on_exit`. A callback call returns
`{ ok = true }` when admitted.

A daemon runs eight of its plugins' programs at once, and two of those places are kept for plugins that
have none running. A program past either limit waits its turn, oldest first, and the wait does not count
toward its timeout or its `duration_ms`. Up to 256 of one plugin may wait, and past that either form
returns `{ ok = false, reason = "exec_limit" }`. Set `exec_concurrency` (1 to 8) or `exec_timeout_ms`
(1 to 300,000) in `[plugins.<name>]` when the plugin declares those integer settings in its manifest.
They set how many of that plugin's programs run at once and their default timeout. These limits count
the programs on the plugin's own machine. A program on another machine starts at once, and that machine
runs at most eight for each daemon that asks.

A process result contains `ok`, `matched`, `exit_code`, `signal`, `stdout`, `stderr`,
`stdout_truncated`, `stderr_truncated`, `timed_out` and `duration_ms`. `ok` means the exit
code was zero. `matched` is true if the regex matched a stdout line, regardless of exit code.
`exit_code` and `signal` are present when they apply. Output is returned as Lua
byte strings. The daemon drains both streams even after reaching their retention limits. Since Lua API
0.14, `error` says in words what went wrong with any program that failed: the last line it wrote to stderr,
how it ended, or why it did not start. Only one that did not run to its end for a reason of Zeno's has a
`reason`.

Since Lua API 0.14, `cwd` may be a file, `{ daemon, path }`, such as a field of the type `file` holds or
`zeno.fs.file(path)` makes. The program then runs on that file's machine, in that directory, with the environment
of a login shell there: it gets the `env` you pass and nothing else of this machine. `ZENO_PANE` is not set,
because the pane is not there. Its failure may have the reason `unreachable`, when it was never sent, or
`unknown`, when the connection was lost and it may have run. It is `peer_too_old` when the Zeno there is older
than protocol 1.32, and `too_large` when the arguments and the environment pass 2 MiB. Zeno never sends a program
twice. Such a program takes none of the eight places.

The timeout kills the process group. Disabling, unloading or reloading a plugin, or handing its
daemon to a successor, sends TERM to its active groups, then KILL after two seconds. The daemon
fails a waiting caller with `cancelled` or `handoff`. A handoff uses exit 75.

#### Inspecting plugin activity

`zeno plugin status` reports handler steps, errors, breaker trips, CPU time, peak memory, exec
activity and intent calls for each daemon's current plugin load. Each coroutine resume counts as a
step. CPU time measures time spent running on the plugin thread. Zeno samples Lua memory while
the state runs, so short-lived allocations between samples may be missed.

A step is slow when it spends more than 25 ms of CPU time. To change the threshold, declare
`slow_handler_ms` in the plugin manifest's `[settings]` as
`{ type = "int", optional = true, scope = "root" }`, then set it in `[plugins.<name>]` in
`config.toml`. Editing only that setting updates the threshold on reload and keeps the counters.

The daemon counts admitted execs, tracks active jobs and measures the longest completed job from
admission. Nonzero exits, signals, launch failures and timeouts count as failures. When the runtime
cancels a job, it removes the job from the active count and keeps it in the admission total.
The daemon counts verb calls answered from memory as calls and counts fresh call-level refusals.
Read `intent.ended` for the outcome of a try after admission.

The daemon keeps the last ten handler errors in memory and returns them in status, oldest first.
Each error has a timestamp in Unix milliseconds, a handler name, a message and any available Lua
traceback. The daemon limits messages to 1 KiB and tracebacks to 4 KiB. Reloading changed plugin
code or restarting the daemon resets the counters and history. A handoff starts them over too.

#### Streaming a program's output

`zeno.spawn(argv, opts?)` starts a process and normally returns a handle on admission. It uses the same
argument vector and daemon login-shell environment as `zeno.exec`. The built-in watch plugin's
`--cmd` uses this environment too. To pass variables set only in the calling shell, supply them
in `env`.

| Option | Meaning |
|---|---|
| `cwd` | Working directory. Defaults to the local pane's directory when the handler is for a pane, or the daemon's home otherwise. Since 0.14 it may be a file, as for `zeno.exec`. A lost connection does not end such a program. `on_exit` has the reason `restarted` or `handoff` when that machine's daemon was replaced, and `unreachable` when the machine was away too long. |
| `await` | With `true`, suspend the action or command until the OS starts the child. A launch failure returns `nil, err` and skips callbacks. Listeners and timers must omit this option or pass `false`. |
| `env` | Environment overrides. A spawn for a pane also gets `ZENO_PANE`, which `env` can override. |
| `streams` | `"stdout"` by default. Use `"stderr"` or `"both"` to select other streams. |
| `match` | Rust byte regex applied by the reader before it wakes Lua. It matches the retained part of each line. |
| `coalesce_ms` | Time from the first matching line to delivery. Defaults to 500 ms, up to 10,000 ms. Zero delivers one line per callback. |
| `max_batch_bytes` | Bytes retained for a batch, including one byte per line delimiter. Defaults to 4,096 bytes and accepts 1 through 65,536. |
| `max_line_bytes` | Bytes kept from one line before filtering. Defaults to 16,384 bytes and accepts 1 through 65,536. |
| `on_lines` | Function called with a batch `{ lines, stream, dropped, truncated }`. |
| `into` | In a pane type, a `zeno.list` that gets the lines in place of `on_lines`, and loses none of them ([5.4](#54-pane-types)). Lines are then collected for 50 ms by default. Since 0.14. |
| `on_exit` | Function called after the last batch, with `{ exit_code, signal, reason?, error? }`. The run reports `reason = "error"` if it could not start or read the process, and `error` says why: for a program that could not start, as `zeno.exec` does. |

Lines are byte strings without their newline delimiters. A batch says `stdout`, `stderr`, or
`mixed`. It counts lines discarded under backpressure in `dropped`. With coalescing disabled,
the reader queues up to 64 lines at a time. A line clipped by the line or batch limit sets
`truncated` on the batch. The reader delivers a final unterminated line when its stream closes.

An admission failure returns `nil, { reason, error }`. `spawn_limit` means the plugin already
holds its allotment of `[plugins].max_spawns` children on this daemon, 32 by default. Streaming
uses separate readers and leaves the exec worker pool available.

`handle:stop()` suppresses future callbacks and sends TERM to the process group. The daemon
sends KILL after two seconds and reaps the child. Reloading plugin code, disabling or unloading a
plugin, changing global limits, and handing off or stopping the daemon also stop its spawns.
Changing the global spawn cap reloads plugins so their initialization can start new children.
An ordinary settings edit keeps a plugin's process callbacks alive. Use a `config.changed`
listener to update values captured at load, such as a timer's interval. If a handoff fails and
the old daemon resumes, it calls the stopped spawns' exit handlers with `reason = "handoff"`.

`zeno plugin status` shows active and total spawns and counts of delivered and dropped lines.
Totals belong to the current plugin load. The daemon logs spawn start, stop and exit by job ID.

#### Watching a PID

Pass a positive process ID and an `on_exit` function to
`zeno.proc.watch_pid(pid, { expected_start_time_ns = stamp, on_exit = fn })`. The call returns a
handle and `{ pid, start_time_ns }`. Keep the timestamp to check that a later registration still
refers to the same process. Omit `expected_start_time_ns` to watch whichever process has the PID now.

The callback receives `{ pid, already_gone, reason? }`. If the process has already exited, the
callback runs after the registering handler with `already_gone = true` and `reason = "gone"`.
The info table omits `start_time_ns` in that case. A different start time returns the current
identity and delivers `reason = "pid_reused"` with `already_gone = true`. A registration failure
returns `nil, { reason, error }`. `handle:stop()` cancels the watch without signaling any process.
The daemon holds up to 256 active PID watches and returns `reason = "watch_limit"` at that limit.
On Linux, a wall-clock step can change the timestamp returned after a daemon restart. Passing
the old timestamp can report `pid_reused` for a process that is still running.

#### Reading and writing files

File paths expand `~` and `~/` against the daemon's home. Paths must be nonempty UTF-8 strings
without NUL bytes. Relative paths resolve against the daemon's current directory. In `init.lua` the file
calls return synchronously. In a pane they wait (section 5.4).

Since Lua API 0.14, `path` may be a file, `{ daemon, path }`. In a pane it may be on any machine that this daemon is
linked with, and the call may then fail with `unreachable`, when nothing was done, or `unknown`, when a write may
have been done. In `init.lua` a file on another machine fails with `not_supported`. `zeno.fs.file(path)`
makes a file of this machine from an absolute path or one that starts with `~`, and `zeno.fs.parent(file)` gives
the directory above, or nil at the root. Neither reads the disk.

| Call | Result |
|---|---|
| `zeno.fs.read(path, opts?)` | `{ ok, content, bytes }`. Reads a regular file as bytes. `max_bytes` can lower the 4 MiB limit. |
| `zeno.fs.write(path, content, opts?)` | `{ ok, bytes }`. Writes at most 4 MiB per call. Defaults to a same-directory temporary file and rename. Set `atomic = false` to write in place, `append = true` to append in place, or `create_parents = true` to make missing parent directories. |
| `zeno.fs.stat(path)` | `{ ok, exists, kind, size_bytes, modified_at_ms }`. Kinds include `file`, `directory` and `symlink`. The latter three fields apply when the entry exists. The timestamp is Unix milliseconds when available. |

Reads can follow symlinks to regular files. Writes accept regular files or a new path. An atomic
write syncs the temporary file before the rename. After a crash, the directory can still name
the previous file. A failed call returns `{ ok = false, reason, error }`. Reads or writes over the
byte limit return `reason = "too_large"`. Invalid arguments raise an error.

Since Lua API 0.14, `zeno.fs.copy(files, directory)` copies a list of files and folders into a directory, and a pane's
code waits for it in a load, a task or a method. The files and the directory can be on any linked machines, each on
another one if need be. Only a pane has it: in `init.lua`, run `zeno cp`. It returns `{ ok = true, files }` with where
each file is now, in the order given.

```lua
view:task("copy", function()
  local copied = zeno.fs.copy(view.scratch.picked, view.fields.directory)
  if not copied.ok then view:fail(copied.error) end
end)
```

A name that is taken in the directory gets a number, as in `notes 2.txt`, and nothing is replaced. A copy may take as
long as it needs. After a second it shows in the window, with a button that cancels it. It also ends when the load, task
or method that waits for it is canceled. A copy that fails returns `{ ok = false, reason, error, files }`: the files
before the one that failed have arrived, `files` says where they are, and nothing is left of the one that failed. When a
file is missing or cannot be read, nothing is copied at all. `reason` is `cancelled` when somebody canceled it,
`unreachable` when a machine is not connected, `io_error` for what `error` says, and `unknown` when a connection was
lost at a moment when files may have arrived.

Since Lua API 0.14, two calls give a list for a pane to show. Its items stay out of Lua, so a directory of 100,000
entries or a log of a gigabyte costs the plugin's memory nothing.

| Call | Its items |
|---|---|
| `zeno.fs.open_list(directory)` | The entries of a directory: directories first, then by name, whatever the case. An item's key is its `file`. |
| `zeno.fs.open_lines(file, opts?)` | The lines of a regular file, read as the pane needs them. An item's key is the line's number, from 1. `follow = true` adds lines as the file grows. |

Both take a path or a file, on any linked machine, and return at once: a handler does not wait for them, and what
goes wrong while the list loads is shown where the items would be. Only code that may change the pane can open a
list, so `title` cannot, and `init.lua` has no pane to show one in. A pane holds at most 16 of them at a time. Keep each in
`view.scratch` and open another only for another file: a list that nothing holds any more ends, on its machine too.

While a window shows the pane, a list of a directory on the daemon's machine is looked at every second, and a file
there that is followed every 250 ms. A pane that comes back on screen has its lists looked at once right away. A list is
read again only when it changed, and looked at less often when a look takes long. Every other list reads again when its
machine was away and is back. `zeno pane items` looks again first, whatever machine the list is of and whether or not
a window shows it, but for a file that is not followed.

In `zeno plugin test` both read the files of `t.file_fixture`, and `zeno.fs.copy` copies them. A directory of this machine, and a file here that is
followed, keep up with the fixtures.

### 7.2 Budgets

| Limit | Default | When it is reached |
|---|---|---|
| Memory per plugin | 16 MiB | The allocation fails, the handler raises, and the plugin is stopped: a state that ran out of memory mid-update cannot be trusted. |
| Instructions per handler | 10 million | The handler is interrupted with an error. The state is intact and the plugin keeps running. |
| Instructions for `init.lua` | 50 million | The load fails. |
| CPU time per handler | 250 ms | The CPU time of the thread that runs the handler, so time spent waiting on the machine is not charged. Measured, not enforced. The same hook reads the thread's CPU clock, and a handler found past the limit is interrupted like one past the instruction limit. A handler that returns past it is counted as a failure after the fact. |
| CPU time for one call of an action or a command | 1 s | Summed over the handler's start and each resume after a prompt, an awaited verb or `zeno.exec`. Each of those steps also has the handler's 250 ms. A handler past the sum when it next suspends is ended as failed. |
| CPU time for `init.lua` | 2 s | Measured the same way. The load fails. |
| Registrations per plugin | 256 listeners, 1024 in-memory timers, 64 actions, 32 commands | The call that would pass the limit raises. |

The CPU-time limit cannot be a hard deadline, because the hook runs only between Lua instructions
and cannot interrupt native code. The host serves snapshots and queues work without waiting for
another thread to act (section 4.5). File calls bound the bytes they move. They still wait on the
local filesystem.
Lua's own pattern matcher is native code the hook cannot interrupt, and a pattern that backtracks
over a long subject would run for minutes. So `string.find`, `match`, `gmatch` and `gsub` in a
plugin are Zeno's port of Lua 5.4's matcher, which answers as Lua's does and charges what it
examines, a byte at a time, to the handler's instruction budget, checking the CPU time as it
goes; `gsub`'s result counts against the memory cap as it grows. The rest of the standard
library's native code does work in proportion to what it is given, which the memory cap bounds.

Plugins load one at a time, on the `plugins` thread, so an `init.lua` that reads a file on a disk that
does not answer holds up the other plugins until it does. A daemon notes on disk which plugin it is
loading, and one that finds a plugin noted at start, because the daemon before it stopped during
that load, starts the plugin turned off until `zeno plugin enable` or the start after. A `zeno plugin disable`
the worker does not answer within 30 s is kept on disk too, and the next daemon to start starts
that plugin turned off. A disable takes effect while a handler runs, and so does a push for each
plugin whose code it changes or takes away: the thread the request arrives on marks those plugins,
the instruction hook stops a running handler of one at its next check, and none of their queued
handlers runs until the worker has carried the request out. A handler stopped that way is not
counted against its breaker.

The budget covers every way a handler can run code. A coroutine has its own hook in Lua, so the
runtime wraps `coroutine.create` and `coroutine.wrap` to install the hook on each new coroutine,
and all of a handler's coroutines draw on one count. `pcall` cannot swallow a budget error: once a
handler is past its budget the hook raises again at every later check, and the runtime counts the
handler as failed whatever it returns.

A handler that fails does not undo what it did. Intents it submitted stay submitted and its store
writes stay written. Lua has no transaction to roll back, and a plugin whose handler must be all or
nothing submits its intent last.

When a plugin stops, for memory, a failed reload or `disable`, the host drops everything it held
for it: listeners, timers, decorations, records that are not persisted, an open prompt, and a
handler waiting on an intent it called with `await` or on `zeno.exec`. The caller gets a failure.
Operations in flight finish and may deliver their ending to a newer load of the same plugin.
Exec completion belongs to the load that submitted it.

The instruction count comes from a Lua debug hook that fires every 10,000 instructions. `[lua]` in
`config.toml` sets `memory_mib` and `handler_instructions` for every plugin. They are not settable
per plugin: a plugin that needs more than the default is one we want to hear about.

### 7.3 The circuit breaker

The breaker counts failures per handler: one listener, one timer, one action or one command. A
failure is a Lua error or a budget reached. A refused intent is not a failure.

A handler is disabled after 5 failures in a row, or 10 within 10 minutes. The plugin keeps running
without it, is reported as `degraded`, and the person is told once per plugin per load, in a
message from Zeno that their window shows as a notice:

> **Plugin `stalls`: a listener stopped.** `on("msg.holding")` at `init.lua:41` failed 5 times.
> Last error: `attempt to index a nil value (field 'pane')`. Stall notices from this machine are
> off until it is reloaded.
>
> `zeno plugin enable stalls` loads it again once it is fixed, and `zeno plugin disable stalls`
> turns it off.

The sentence before the commands is the plugin's `impact` line from `plugin.toml` (`impact =
"Stall notices from this machine are off"`), so the notice says what the person lost. A built-in
plugin's notice adds that it ships with Zeno, so this is likely a bug in Zeno. A plugin stopped
for memory, or one that failed to load, sends the same notice with its own first line. One load
error is told once in ten minutes per plugin, however many pushes repeat it and whatever was fixed
or broken in between, so saving a broken `init.lua` ten times raises one notice. A plugin refused
at the push, before any of it loads, is told the same way. An `ephemeral` plugin's failures are
not told: whoever loaded it reads them in the command's answer and in `zeno plugin status`. Each
attached daemon tells its own copy of a pushed plugin's error, so a window on two machines can
show two notices for one mistake. The notice is sent by the daemon that runs the
plugin, and reaches the person on the machine their messages are kept on; while the two are not
linked it waits, and is told once they are. It carries no buttons: no handler in the daemon answers
a notice's options yet.

A reload clears the breaker. Nothing re-enables a handler on a timer: a handler that fails five
times on the same input fails a sixth time.

### 7.4 With every plugin broken

A pane's state, its header and its row are computed in Rust from detection and reports, and no
plugin sits between them and the screen. With every plugin failed, disabled or absent, panes show
their agent state exactly as before. What is lost is what the plugins did: no threshold
compaction, no helper or stall notices, no decorations. `zeno pane compact`, messaging and the
doorbell are Rust and keep working. `zeno window` adds one line under each daemon for every
plugin it reports failed, stopped or degraded, naming it and what stopped, in a warning's color for
a built-in plugin.

## 8. State and timers

### 8.1 `PluginStore`

Each plugin has one store with two scopes: its own, and one per pane.

```lua
zeno.store:get(key)            -- any JSON value, or nil
zeno.store:set(key, value)     -- value: nil, boolean, number, string, array, or string-keyed table
zeno.store:update(key, fn)     -- stores what fn(value) returns
zeno.store:delete(key)
zeno.store:keys()

local s = pane:store()           -- the same five methods, scoped to this pane
```

`update`, since Lua API 0.14, reads a value and stores the one `fn` makes of it, with nothing
written in between. A plugin whose code runs in several states at once, its own and one for each of
its open panes, uses it wherever a new value depends on the old one:

```lua
zeno.store:update("opened", function(count) return (count or 0) + 1 end)
```

`fn` gets the value, or `nil` when there is none, and returns the one to store, or `nil` to delete
the key. `fn` may not call Zeno: any call in it raises, a read of the store included. When `fn` raises,
the error passes through `update` and nothing is stored. `update` returns what `set` does.

A write changes memory at once and marks the store dirty. The worker saves a dirty store one
second after the first write since the last save, the way `Persister` delays the state file, and
`Runtime::flush` saves immediately. A read always sees the last write. A crash can lose up to that
second of `set` calls, and a plugin for which that matters uses a durable timer, which is saved
sooner (section 8.3).

The file is `~/.zeno/daemon/<install>.plugins/state/<plugin>.<source>.json`, written with
`persist::replace` (temporary file, `sync_data`, rename). `<source>` is where the plugin came from:
`builtin`, `local`, `user`, or `package-` and the first 16 hex digits of the SHA-256 of `package:`
and the package's repository, followed by `#` and the package's directory for a package in a
directory of its repository.

```json
{
  "version": 1,
  "plugin": "compaction",
  "source": "builtin",
  "global": { },
  "panes": { "p2rx7eebh6": { "crossed": true, "nudged": false } },
  "closed_panes": { },
  "timers": [ { "key": "wake:1", "at_ms": 1796400000000, "pane": "p2rx7eebh6", "data": { } } ],
  "records": [ ],
  "banners": { },
  "banner_answers": [ ]
}
```

| Rule | |
|---|---|
| Size | 256 KiB per plugin, measured on the file as it would be written, so keys, durable timers and persisted records all count, and checked at every call that adds to it. 4 MiB for all plugins on one daemon. The call that would pass either returns `nil, "store_full"`. A key is at most 128 bytes. Two parts of the file do not count, because the runtime writes them and the plugin cannot delete from them: the remembered operations, and `banner_answers`, which holds at most 2048 marks. Past that the oldest mark goes, `plugin.banner.mark_dropped` is logged at warn, and the plugin may hear that answer again. |
| A pane closes | Its entry moves from `panes` to `closed_panes`, so a pane reopened within the hour gets its state back. `pane.forgotten` deletes it. |
| A plugin is removed | Its file stays. `zeno plugin forget <name>` deletes it, and the file of every other plugin of that name the daemon does not have, keeping those of the copies it has. A plugin that comes back finds its state. |
| A file does not parse | It is renamed `<plugin>.<source>.json.corrupt-<seconds>`, as `persist::move_aside` does, the plugin starts empty, and `plugin.store.corrupt` is logged at warn. |
| A file named `<plugin>.json` | Zeno 0.31 wrote it, before a file's name held the source. At the next load the plugin of that name in the highest layer takes it, and its durable timers and operations, whether or not that plugin is turned off. A file of that plugin's own is older, and is renamed `<plugin>.<source>.json.replaced-<seconds>`. A package plugin whose repository the daemon has not been told keeps using `<plugin>.json` until it is. A taking that fails, as on a read-only disk, is tried again at the next load. Until one succeeds, the plugin runs on `<plugin>.json` and saves to it with its own source, so that only it takes the file: a plugin that replaces it meanwhile runs on a store of its own. `zeno plugin forget` keeps the file while a plugin that may take it is installed. |
| A newer `version` | The plugin is not loaded, and the file is left alone. An older daemon must not rewrite a newer daemon's state. |
| A save fails | Logged as `plugin.store.write_failed` and retried at the next write. The plugin keeps running on memory. |

The format follows the state file's rule in `daemon/persist.rs`: a new field needs a default, a
field is never renamed, and anything else raises `version`.

### 8.2 Across a handoff

The handoff in `daemon/handoff/mod.rs` already has the two points this needs: the old daemon
settles its pane readers and captures state before it sends, and the successor adopts the panes,
sends `Ready`, and serves only after `Commit`. Plugins join it like this:

1. **Quiesce.** Before its pane readers stop, the old daemon freezes `verbs`: it waits up to
   5 s for the intent it is carrying out to return, carries out nothing more, and seals its two
   journals, which the successor reads. Calls are still bound, with a submission, and wait.
   Requests a `plugin-carry` thread has already sent are abandoned: a late answer is discarded.
   Only once frozen does it refuse messages, so it refuses no plugin's post as a handoff's. When
   the readers have settled it sends the worker `Quiesce`.
   Each plugin finishes the handler it is in, the worker delivers every completion that has already
   arrived, so that a plugin's store records what is known to have run, and the pool stops: no
   listener and no timer runs until `Resume`. What arrives after that is kept. The worker answers with every
   plugin's state serialized from memory, which is the truth even when a save has failed, and
   then tries to save. While the handoff waits, due timers wait too, between one handler and the
   next, so a burst of them does not hold the worker past the deadline; a `zeno.after` timer is
   in memory, and one the handoff leaves unrun is not carried.

   A plugin whose handler is still running after 5 s, as one is that reads from a disk that hangs, is
   left behind: its store is sent as it stood, `plugin.stuck` is logged, and whatever its handler
   calls next waits. If the handoff fails, the handler goes on from there. If plugins are still
   loading after 10 s the handoff fails as it does when a pane cannot be captured, saying so, and the
   old daemon carries on.

   A reload, a push or a `disable` does not wait for a stuck handler either. The plugin's new code
   loads beside it, with the store as it stood, and `plugin.left_behind` is logged. When the old
   handler's call returns, its next call to Zeno raises, so it changes nothing more.
2. **Send.** `Session` says how many plugin states follow (`plugin_states`). Each travels as a
   handoff message of its own, `PluginState` (section 17.1). A message of its own keeps each under
   the 16 MiB a frame may hold whatever the panes add to `Session`: one plugin's state is at most
   256 KiB. A successor whose protocol is before `PLUGINS` is sent none, and `plugin_states` is 0.
3. **Stage.** The successor keeps the states in memory. It writes no file, loads no plugin and runs
   no `init.lua`: until the handoff is confirmed the old daemon may still resume, and its files are
   the shared directory's.
4. **Serve.** The successor writes the staged states and loads its plugins at the point it arms
   its persister and starts its doorbell: after the `Serving` exchange, when the old daemon can no
   longer roll back. `Commit` is too early, because the old daemon can still take the session back
   after it. The plugins receive `daemon.started` with `how = "handoff"` and judge every subject
   again. A durable timer that came due during the handoff fires now, once, on the successor.
5. **Refused or failed.** The old daemon sends the worker `Resume` and thaws `verbs`, which
   unseals the journals, writes down what was called meanwhile and carries it out, in order. The
   worker carries on with the queue it kept, timers that came due fire, and each plugin receives
   `resync` and judges again. On success the old daemon stops with the calls that waited undone
   and unrecorded.

**What a handoff does to work in flight.** The successor reads the journals as they stood at the
freeze. An intent queued and not started, and a line queued with the typist and not yet typed, did
not run: the successor ends each `gave_up` with `restarted`. A try sent to another machine and not
yet answered is sent again by the successor, and the far daemon's record answers it. A call made
after the freeze is in no journal, and nobody is told of it.

So a plugin records an intent as done when `intent.ended` says so, not when it calls, and calls
again from `daemon.started` for whatever its store does not show as done, under the operation name
it used before. The daemon that acts answers a repeated name from what it remembers of the
operation ([`contracts.md`](contracts.md), section 4.4), and where it remembers nothing a guard
makes the repeat harmless: a compaction that ran raised the pane's context generation, so the
repeat is refused for its `context_generation` guard, and a wake-again or a notice about a stall
carries the holding it was decided on. Typing with no guard can happen twice.

When the context generation rises, the daemon also clears the pane's `context_used` until the
agent next reports it. Otherwise a successor judging from `daemon.started` would apply the last
percentage of the old context under the new generation, and compact an agent that had just been
compacted. The compaction port tests a takeover between the agent taking the line and its next
report.

An older daemon has no plugins and sends no `PluginState`. A successor that receives none loads
from the files, or starts empty.

Both daemons share a directory, so the files alone would usually be enough. We carry the bytes
anyway so that the successor never depends on a write having reached the disk, which is the rule
the rest of the handoff follows.

Operation bindings carry the compaction, helper and stall notice results. The pane carries the
current dialog and whether its notice reached the conversation, so the successor can guard a
banner against that same dialog.

An orderly stop is the same as step 1 without the answer: `Stop` saves every dirty store before the
worker returns.

### 8.3 Timers

```lua
zeno.after("10s", fn)          -- once; returns a handle with :cancel()
zeno.every("1m", fn)           -- repeating; registered in init.lua only; returns a handle too
zeno.at(1796400000000, fn)     -- once, at a time; returns a handle; not durable
zeno.schedule{ key = "wake:1", after = "20m", pane = pane.pane, data = { prompt = "..." } }
zeno.schedule{ key = "wake:2", at_ms = 1796400000000 }
zeno.unschedule("wake:1")
zeno.scheduled()               -- the plugin's durable timers
```

Write a duration as a string with a unit, such as `"500ms"`, `"10s"`, `"2m"`, `"1h"`, or `"1d"`.
A day is 24 hours. A bare number is an error because nobody can tell from `zeno.after(30, fn)`
whether it means seconds.

`after` and `every` hold a Lua function, so they live in memory and end with the plugin's state.
They run on the monotonic clock. A plugin rebuilds them in `init.lua`, from its store when it needs
to: the `helpers` plugin keeps `need_since_ms` per pane and arms `after` for what remains.

`schedule` is durable. It stores a key, a wall-clock time, an optional pane and JSON data in the
plugin's file, and when it is due the plugin receives a `timer` observation. A timer scoped to a
pane is dropped with the pane's store entry. Scheduling a key that exists replaces it. A plugin may
hold 1024 durable timers.

A durable timer is delivered at least once:

- `schedule` and `unschedule` are saved when the handler that called them returns, not a second
  later. Until that handler returns, the schedule is not durable, and a command that schedules
  reports success only after it.
- If that save fails, `schedule` has not happened: the entry is taken back out of memory, and an
  action or command that called it fails with "could not save the schedule" instead of what its
  handler returned.
- Each `schedule` call gives its entry a new generation number. The entry leaves the file after its
  `timer` handler returns without an error, in the same save as whatever the handler wrote, and
  only if it still has the generation that fired. A handler that schedules the same key again
  keeps its new entry.
- A crash during the handler leaves the entry, and it fires again at the next load, so a handler
  may run twice for one timer and must tolerate that. `attempt` counts from 1.
- A timer scoped to a pane that is closed is not delivered. It waits with the pane's entries and
  fires when the pane reopens, with `late_ms`, or is dropped at `pane.forgotten`.
- A handler that raises is tried again after 1 s, 10 s and 60 s, then the timer is dropped and
  `plugin.timer.dropped` is logged. Each failure counts toward the breaker.
- A timer whose time passed while the daemon was down fires once at load, with `late_ms` saying by
  how much.

A `FakeClock` advanced by a test runs every timer due in the interval, in time order, each seeing
the clock at its own due time.

## 9. Scope and ownership across machines

A daemon linked to others mirrors their panes and groups (`Linked` in `daemon/api/linked.rs`). A
plugin's code is pushed to every daemon the window is attached to, so the same listener exists on
each. Scope decides which daemon's copy hears an observation.

```lua
zeno.on("pane.state", fn)                      -- scope = "local"
zeno.on("pane.state", { scope = "all" }, fn)
```

- **`local`**, the default, hears pane events from the daemon that holds their PTYs and group events
  from their home daemon. It also hears the local daemon's `person.reach` events.
- **`all`** also hears events about mirrored panes and groups, and hears `machine.changed` for
  linked machines. A plugin can check `owned` on a pane or group record when deciding which copy
  should act. A newly encountered peer below protocol 1.32 announces `state = "too_old"` with
  `daemon` absent when the link has yet to learn its identity.

A mirrored pane uses the observer daemon's root, harness and directory settings. The pane's
published harness and directory select the scoped settings for that observer.

`msg.read` fires for groups this daemon keeps or replicates. A group only followed through the
linked daemon's API feed does not supply its members' read positions over that feed.

A targeted `intent.ended` reaches the plugin that submitted it regardless of scope. If the
plugin is off for that pane when the intent ends, the listener gets the ending when the pane's
settings turn the plugin back on.

Timers, actions and commands run on the daemon they were registered or invoked on, and have no
scope.

Reading is not scoped. `zeno.panes()` returns mirrored panes too, each with `owned` and
`machine`, so a `local` listener on a group can read its members wherever they run. A mirrored
pane whose link is down has `state == "unreachable"`.

An intent on a pane this daemon does not own is sent to the owner over the link as a try
(`PeerFrame.verb_try`), and the owner applies every guard. A try that sets a field newer than the
owner's protocol minor is refused `peer_too_old` here and never sent. If the link is down the
try waits for it, and ends `gave_up` with `unreachable` if its deadline comes first. If it was sent
and no answer came by then, it ends `unknown` with `no_answer` (section 4.5).

**One owner per subject.** A built-in plugin checks ownership before acting. For example,
`stalls` observes every holding so the long-dialog watch knows when a local pane has an unread
message in a group kept elsewhere.

| Plugin | Subject | Which daemon acts |
|---|---|---|
| `compaction` | A pane | The pane's own daemon. It needs nothing from elsewhere, so it keeps working with the laptop asleep. |
| `stalls` | A group | The group's home daemon. It reads members on other machines from the mirror, and a member whose machine is unreachable is itself something to tell whoever waits. |
| `helpers` | A helper pane | The helper's daemon. Its watch reads the parent's `in_reach` and posts through the message router, including to a linked parent. |

Only the group's home judges a group stall. A daemon that cannot reach that home resumes
following its group watches when the link returns.

**What a group's home knows about a member elsewhere.** A stall is judged from facts only the
member's own daemon has: whether a wake for it is pending, rung, left unsent or held and why,
whether its prompt is covered, whether its parent will hear of a block, and whether its pane closed
and who closed it (`stalls::members`). The mirror carries pane records, group records and the
message log, and none of these. So the member's daemon works them out, in Rust as it does today,
for each (member, group), and sends them to the group's home over the link as `MemberHolding`
(section 17.1) on every change. The home's `zeno.holding()` returns them beside its own
members'.

When a link comes up, the member's daemon sends every entry it has, followed by
`MemberHoldingsEnd`. Each entry carries the daemon's run identity and the link's epoch. The
home publishes the replacement when the end marker matches both and accounts for every entry. The
member disappears from the watch if it read everything or left while the link was down. A partial
snapshot leaves the last confirmed facts stale. Deltas within a completed epoch apply as they
arrive.

While the link is down the home keeps the last values with `stale = true`. Its plugin then tells
whoever waits that the member's machine cannot be reached, and does not judge the member on old
facts.

One pair of versions is left without a stall judge: a member on a daemon that has the `stalls`
plugin, in a group whose home daemon is older than `GROUP_HOME_STALLS` (1.20). The old home judges only its own
members, and the new daemon no longer judges for another's group. We accept the gap. An app
upgrades every daemon it attaches to by handoff, so the pair lasts only where a handoff was
refused, and `zeno window` already says which machine's daemon is older.

`WakeAgain` for a member elsewhere is carried to the member's daemon with `expect = { holding = h
}`, the holding the home judged, whose `first` is the sequence number of the message the home
believes the member holds first. That daemon refuses for the `holding` guard if the member has read
past it, and its memory of operations makes a repeated request ring once.

**Long blocks.** A long block is about one pane, not a group, so that part of the `stalls` plugin
listens on the pane's own daemon. It and a group stall's escalation both tell the person with
`zeno.post{ to = "@human", track_reply = true, ... }` about the pane. The pane's daemon carries
out both posts under one operation name, `"blocked:" .. pane.pane .. ":" .. pane.block.number`,
with `expect = { block = ... }`. The block's `number` names one block. The daemon refuses a post
if the pane has left that block, so a notice about one dialog never claims a later one. When both
notices use the same operation, the second ends `done` with `already`, and the person hears of
the block once.

## 10. Code distribution and reload

### 10.1 Built-in plugins

`assemble_daemon_data` in `./dev` copies the repo's `plugins/` directory into the data directory
as `zeno-daemon-data/plugins/`. It travels with the daemon everywhere the daemon goes: in the
bundle, in the archive sent to an SSH machine, beside a SwiftPM build. `Data::locate` already finds
the directory. `plugins/` is not added to `REQUIRED`: a daemon whose data has no plugins starts and
says so in `zeno plugin status`.

A built-in plugin and the daemon are the same build, so no version check applies between them. The
daemon reads the built-in plugins once, at its first load, and runs that copy until it ends: an
upgrade replaces the install, and with it the directory, under a daemon still running, and the next
version's plugins can need a Lua API it lacks.

### 10.2 Pushed plugins

The app reads `init.lua`, `~/.zeno/plugins/` and installed packages on the machine it runs on,
and pushes them to every daemon it is attached to, in the same pass that sends settings
(`send_settings` in `zeno-daemon-client/src/follow.rs`). A daemon reads no config file, and it
reads no plugin file outside its own directories either.

The request is `SetPlugins` (section 17.1). It is a whole replacement: the sources, every file's
bytes, and the resolved `[plugins]` settings. The daemon:

1. Checks the push before it writes anything. A problem with the push as a whole refuses it, and
   nothing changes: more than 64 plugins, more than 8 MiB in all, or settings that do not read. A
   problem with one plugin rejects that plugin only: more than 256 files or a file over 1 MiB, a
   name outside the pattern of section 5.1 or other than its `plugin.toml`'s, the same plugin twice,
   a path that is not relative or holds `..` or an empty part, two paths equal when case is ignored,
   a file whose bytes do not match its declared SHA-256, or a `plugin.toml` that does not read. A
   rejected plugin is not written with the generation and shadows nothing, so a built-in plugin of
   its name runs, and `zeno plugin list` reports it as failed with its problem until the next
   push. The app reads a `plugin.toml` with the same parser, and passes on unchecked the settings of
   a plugin whose manifest does not read, so one broken plugin never holds back the rest of
   `config.toml`.
2. Writes it as a generation: `~/.zeno/daemon/<install>.plugins/code/<generation>/`, where the
   generation's name is the first 16 hex digits of the SHA-256 of its `manifest.json`. The layout
   inside is `<source>/<name>/...` with `manifest.json` listing every file's SHA-256, the settings,
   and which app pushed it. It is written to `code/.staging-<random>/` first, every file and
   directory in it is fsynced, and only then is it renamed to its name and `code/` fsynced. A
   directory under a generation's name is therefore always complete, even after an I/O error or a
   power loss. A generation that already exists is used as it is only after every file in it is
   read back and matches the manifest; otherwise it is removed and written again. A generation is
   never changed once installed.
3. Points `code/current`, a one-line file, at the generation, with `persist::write` (temporary
   file, fsync, rename, fsync the directory). That rename is the whole switch: a directory cannot
   be renamed over one that holds files, and a file can.
4. Tells the worker to load. Plugins whose files and settings did not change are left running.
5. Answers with a report per plugin and removes every generation but the current one and the one
   before it. `zeno plugin reload --from-disk`, and `zeno reload` with no window, print each
   plugin that did not load as `<file>:<line>: <message>` and exit 1.

Steps 1 to 3 run on the thread the request arrives on, so a push is written, or refused, whatever
the worker is doing. One mutex covers steps 2 and 3 and the message to the worker, so two pushes
never interleave and the worker loads them in the order they were written. A push that is refused
stops no plugin. A handoff waits for a push being written, and one that arrives during it waits
until it is decided. A daemon that stopped part way restarts from `current`: before step 3 that is the
old generation. Staging directories and generations nothing names are removed at start.

A daemon that starts with no window attached, after a reboot or on an SSH machine, loads the
built-in plugins and then the generation `code/current` names, with the settings in its manifest.
That is how a remote daemon keeps compacting with the laptop closed.

When two apps are attached to one daemon, the last push wins. `manifest.json` records which, and
`zeno plugin status` says so. We do not merge two users' plugins.

The app pushes on config load, on `zeno reload`, and when a watched plugin file changes. The
Swift `ConfigWatcher` gains `init.lua` and `~/.zeno/plugins/`. It pushes nothing to a daemon
older than itself: that daemon may lack the Lua API the config's plugins are written for, and
Zeno asks it to hand over to the app's own daemon, which is pushed to once it serves. A plugin a
daemon will not load for its `api` is listed as `needs_api`, and the person is told why.

### 10.3 Version checks

Replaced by [`contracts.md`](contracts.md), section 2.

## 11. The Lua API

### 11.1 Registration, in `init.lua`

Replaced by [`contracts.md`](contracts.md), sections 5.2, 5.10 and 5.11.

### 11.2 Reading

The pane and group records come from the API projection. A linked pane uses the record published
by its own daemon, including its facts, pending commands, episodes and capabilities. Agent keys
outside the named facts live in `facts.other`. The pane adds `owned` and its methods.

`zeno.panes` takes the pane filter of `contracts.md`, section 5.3. `zeno.pane` also takes a
participant name. Every read in one handler uses the same snapshot, including
`zeno.holding{ group, member, pane }` and `zeno.machines()`. The daemon keeps that snapshot in three
parts, for its own panes and windows, its messages and the linked machines, and makes each again only
after something in it may have changed. Every plugin reads the same one.

`zeno.holding{ pane, own = true }` also counts unread posts that Zeno made for the calling
plugin and addressed to the pane. Its daemon supplies the view, including when the pane is linked.
The plugin's own posts count until the recipient reads them. When those posts contribute to a
holding, the view has no guard revision. A holding for one of those posts alone carries the
recipient, group, sequence number, time and author. After a plugin uses this filter, its
`scope = "all"` listeners also get `msg.holding` changes for those posts on linked panes.

The holding's delivery facts are on the holding itself. Read the member's state and unread input
with `zeno.pane(holding.pane)`. Pass the holding or its opaque `revision` to a guard with the
group, member and first unread post it identifies. A restart of the member's daemon or a new link
changes the revision even if the same messages are still unread.

See [the contract](contracts.md), sections 3.2 through 3.5 and 5.3, for the supported names.

### 11.3 Acting

Replaced by [`contracts.md`](contracts.md), sections 4 and 5.4. Section 4.7 covers the workspace
verbs, including the window sidebar, `zeno.pane.resize`, a tab's `layout` and
`zeno.workspace.batch`.

### 11.4 State, timers, publishing

Replaced by [`contracts.md`](contracts.md), sections 5.6 to 5.8.

### 11.5 Errors

Replaced by [`contracts.md`](contracts.md), section 5.12.

### 11.6 The compaction plugin, as a worked example

Replaced by [`contracts.md`](contracts.md), section 8.1.

### 11.7 The wake plugin's delivery contract

Removed with the `wake` plugin. `zeno schedule` runs a command at a set time, and waking a
pane's agent is one use of it ([`cli/schedule.md`](cli/schedule.md)).

### 11.8 Policies for new conversations

A plugin declares the policy new groups start with in `init.lua`, and may declare again from a
`config.changed` listener, so a changed setting reaches the next group without a reload. Each call
replaces the plugin's earlier one. Calling it from any other handler is an error. Both `default`
and `named` are optional. A named rule applies when `group new` or `join` creates a group with that
name, ignoring ASCII case. A group an addressed post or a Zeno notice creates uses the default.

```lua
zeno.group_defaults{
  default = { delivery = "when_idle" },
  named = { review = { may_override = { "director", "@human" } } },
}
```

Each policy takes the fields of a policy file, and only the fields given count. Lua spells the
deferred delivery mode `when_idle`. An empty table stands for an empty list of recipients, roles
or members, and an empty list given replaces the one under it. A misspelled field, invalid name, or
duplicate group name in a declaration fails the call.

A new group's policy is built in layers: the daemon's own fallback (every member rings and may
address everyone and the person, anyone manages the group, delivery is `now`), then every running
plugin's `default` laid over it field by field, then the named rule for the group's name laid over
that. Plugins are merged built-in first, then from packages, `~/.zeno/plugins/` and `init.lua`,
and in name order within a layer, a later one's field replacing an earlier one's. So a rule that
gives only `may_override` keeps the default's `delivery`. The built-in `conversation` plugin
declares only the fields set in `[plugins.conversation]`, so a group made before any plugin
loads starts as one made after. An explicit `group new --policy` wins over every declaration.

Write names as the group's home sees them, including `name@machine` for a remote participant. Use
`*` and `@human` as in a policy file. A fresh remote daemon receives user plugins and settings when
a window attaches.

The home daemon checks admission and the first post against the chosen policy before creating a
group. It records the whole starting policy with the group, so a later declaration changes only
future groups. To change a group that exists, use `group set`, `pause`, or `resume`. Replicas use
the policy committed by the group's home.

## 12. Messages, prompts and decorations

### 12.1 Tracked posts to the person

Set `track_reply = true` on `zeno.post{ to = "@human", ... }` to receive a `msg.answered` event
when the person answers. Tracking defaults to false and requires `@human` as the sole recipient.
Pass `options` to offer answers. The person can pick an option or reply in their own words.

```lua
zeno.on("msg.answered", function(ev)
  if ev.data and ev.data.topic == "cache-policy" then
    zeno.store:set("cache_answer", ev.answer or ev.reply)
  end
end)

zeno.action("question", { title = "Ask about the cache", pane = "required" }, function(ctx)
  zeno.post{
    to = "@human", track_reply = true, about = ctx.pane,
    body = "Keep the build cache across SSH reconnects?",
    options = { "Keep", "Clear" }, recommended = "Keep",
    data = { topic = "cache-policy" },
  }
end)
```

With no `operation`, each post gets a fresh ID. The event carries `operation`, `data`, the
`pane` named by `about` if supplied, and either `answer` for an option or `reply` for typed text.
`group` names the conversation. `question` and `entry` are the numbers of the post and its answer
there.

The conversation's home daemon stores the tracking metadata. Zeno records delivery after all
matching listeners succeed. An unacknowledged answer can be replayed on reload, restart or
reconnect, so use `group` and `entry` to make side effects idempotent. Answers wait while the
publishing plugin is missing, disabled or has no listener. The home must still hold the question
and answer, and Zeno must still know the pane if the post named one.

A post can wait for the pane's daemon or the conversation's home daemon. The pending intent
appears in `zeno plugin status`. Tracked posts require protocol 1.21 on every hop to the home,
even for notices without options. A daemon on 1.20 would lose the plugin's source. Zeno refuses
the intent with `peer_too_old` before writing the post.

Section 5.9 of [`contracts.md`](contracts.md) defines reply routing and delivery.

### 12.2 `ui.pick` and `ui.input`

Replaced by [`contracts.md`](contracts.md), section 5.9.

### 12.3 Pane decorations

Replaced by [`contracts.md`](contracts.md), sections 3.2 and 5.8.

## 13. Configuration

`config.toml` gains two root keys, `plugins` and `lua`, and one key inside `[harness.<name>]` and
`[[directory]]`.

```toml
[lua]
memory_mib = 16
handler_instructions = 10000000

[plugins]
max_spawns = 32
threads = 4

[plugins.compaction]
compact_at = 85
nudge_at = 70

[plugins.stalls]
after = "2m"
enabled = true

[harness.codex]
plugins.compaction.compact_at = "none"

[[directory]]
path = "~/src/big-repo"
plugins.compaction.nudge_at = 60
```

**Checking.** `zeno-core`'s `config::parse` keeps refusing unknown keys. For `[plugins.<name>]`
it needs to know which keys `<name>` declares, so `parse` takes the set of `plugin.toml`
`[settings]` tables the app has read. A key a plugin did not declare is refused. A table for a
plugin that is not installed is refused. `enabled` is accepted for every plugin. The `user` plugin
declares nothing, so `[plugins.user]` takes any keys, which is the one place an unknown key passes:
there is no `plugin.toml` to check it against.

**Resolving.** Each key resolves on its own, most specific first: the pane's own value, then each
`[[directory]]` holding the pane's directory (longest path first), then `[harness.<name>]`, then
`[plugins.<name>]`, then the default in `plugin.toml`. This is `Placed` in the daemon's
`plugins/settings.rs`, and it stays in Rust: it is the rule `compaction-thresholds-scoping`
records, applied to every plugin. `pane:config()` returns the result, and `zeno.config` the root
table.

**A pane's own value.** `zeno plugin set --pane otter compaction.compact_at 90` sets it, and
`--unset` removes it. The daemon checks it against the plugin's `plugin.toml` and keeps it on the
pane's record (`Pane.plugin_settings`) for as long as the pane lasts.

**Compaction's existing keys.** `compact_at` and `compact_nudge_at` at the root, in
`[harness.<name>]` and in `[[directory]]` are replaced by `plugins.compaction.compact_at` and
`plugins.compaction.nudge_at` in the same three places. Zeno is before 1.0 and keeps no alias.
`zeno pane compaction` stays as a core verb and is a short form of `zeno plugin set`. This
revises `compaction-thresholds-scoping` (level `none`). The daemon still publishes what each
pane's two thresholds come to and where each was set (`Pane.compaction`), which `zeno window`
and `zeno pane compaction` show; it reads them from the plugin's resolved settings.

**The timing constants.** Each port turns its feature's constants into settings with today's values
as defaults: `plugins.helpers.settle = "10s"`, `plugins.stalls.after = "2m"`, and so on. The
`ZENO_DAEMON_*_MS` environment variables for those features go, and the integration tests push
settings instead (section 15.3).

**Read-only.** Lua gets settings as plain tables that raise on assignment. Nothing a plugin does
writes `config.toml`. A plugin that wants a value the person can change at runtime keeps it in its
store and offers an action to set it.

## 14. Actions, commands, and the daemon API

### 14.1 Actions

Replaced by [`contracts.md`](contracts.md), sections 5.11 and 6.1.

### 14.2 CLI commands

Replaced by [`contracts.md`](contracts.md), section 5.11.

### 14.3 Records and events on the daemon API

Replaced by [`contracts.md`](contracts.md), sections 3.6 and 6.2.

## 15. Testing

### 15.1 `zeno plugin check`

`zeno plugin check <dir>` reads `plugin.toml`, compiles every `.lua` file, runs `init.lua` in a
real state against a `Host` that refuses every intent, and reports what it registered: listeners,
timers, actions, commands, with any error. It needs no daemon. `./dev` runs it over `plugins/`.

It also warns when a direct `zeno.exec` call inside an inline `zeno.on` listener visibly
omits `on_exit`. It reports the call's file and line. The runtime checks calls through helpers
and options supplied at runtime when the listener runs.

It reads the plugin's pane types (section 5.4), and one that cannot be read is an error. It warns about
a `view.fields.x` that the type does not declare, a key that the default keymap takes first, and in any
file a `cwd` made from a file's `path`. These look at the text of the file, so they see only what is
written out: a field reached through another name is checked when it is used.

### 15.2 `zeno plugin test`

`zeno plugin test <dir>` runs each `tests/*.lua` file in a fresh `Runtime` with a `FakeClock`, an
in-memory `PluginStore`, and a `Host` that records. Nothing sleeps and nothing touches the network
or the disk while plugin handlers run. The host keeps plugin files in memory and refuses
subprocesses without a fixture. The Rust harness can supply exec results on its fake clock.
Script the next spawn with `t.spawn_fixture(events)`. An event
has `stdout`, `stderr` or `exit_code`, and can specify `at` as a duration after launch. Declare a
process with `t.pid_fixture(pid, start_time_ns, exit_after?)`, then use `t.advance()` to deliver
its exit. A PID with no fixture is already gone.
`zeno plugin test <dir> [TEST]...` runs the files named, or the `.lua` files of the
directories named, in their place.

Both commands take the user plugin too, as `~/.zeno/init.lua` or the directory holding it, and
read it as the app pushes it (section 10.2): `init.lua`, `panes/` with the modules in its folders, the
`.lua` files directly beside them, and the `tests/*.lua` beside them, which are its tests. A directory with a
`panes/` needs no `init.lua`. Nothing else in Zeno's home is read.

```lua
local t = require("zeno.test")

t.case("compacts once per crossing", function()
  t.config{ compact_at = 80 }
  local otter = t.pane{ callsign = "otter", harness = "claude", session = "s1", state = "idle" }

  t.facts(otter, { context_used = 81 })
  t.expect_intent{ intent = "compact", pane = otter, expect = { session = "s1" } }

  t.facts(otter, { context_used = 85 })
  t.expect_no_intent()

  t.facts(otter, { context_used = 40 })
  t.facts(otter, { context_used = 82 })
  t.expect_intent{ intent = "compact", pane = otter }
end)
```

| Call | |
|---|---|
| `t.pane{...}`, `t.group{...}`, `t.close(pane)`, `t.forget(pane)` | Build the world. `t.pane{ machine = "devenv", owned = false }` makes a mirrored pane and adds `devenv` to `zeno.machines()`. `directory = ""` is a shell whose directory is not known, which reads as nil. Left out, a shell is in `~/project` and any other pane has none. |
| `t.pane_text(pane, { rows, [oldest_row], [turn_row], [turn_moved], [alternate] })` | Set what `zeno.pane.read` finds in a pane. `rows` is a list of strings, oldest first, numbered from `oldest_row` (0 when left out). Without `turn_row`, a read of the turn returns `cannot`. |
| `t.pane_type(pane, { [description], [fields], [revision], [items] })` | Set what `zeno.pane.describe`, `zeno.pane.get` and `zeno.pane.items` find for a pane. `description` has any fields that `zeno.pane.describe` returns, and lists left out are empty. `items` is a table of lists by their ids. |
| `t.latest_calls()` | List what `zeno.pane.call_latest` was asked for, oldest first, each as `{ pane, method, args }`. |
| `t.group_log(group, { entries, [held_after], [deleted] })` | Set the log `zeno.msg.history` finds for a group. Each entry is as the API gives it, such as `{ number = 4, post = { author = "otter", body = "Done" } }`. One with no `number` follows the one before it. `t.post` adds its post to the log. |
| `t.forwards([forwards])` | Set the SSH forwards `zeno.forward.list` finds, such as `{ machine = "devenv", listen = "127.0.0.1:3000", to = "127.0.0.1:3000" }`. `id` is made up and `active` is true when left out. Called with nothing, the read returns `unsupported`, as it does on an SSH machine. |
| `t.group_default([name])` | Returns the policy a new group of that name, or with no name, would start with: the daemon's fallback with the plugin's declaration laid over it. |
| `t.state(pane, to, source)`, `t.facts(pane, {...})`, `t.session(pane, id, change)`, `t.orphan(pane, parent)` | Change a pane. |
| `t.turn(pane, {...})` | Begin a turn. By default, it starts now, takes the next episode number, and has `by = "typed"`. Override `since_ms`, `number`, or `by`. |
| `t.update_pane(pane, {...})` | Change several pane fields in one batch. Use `t.null` to clear an optional field, such as `rest`. Both this call and `t.pane` accept a `program_status` list in the same format as a live pane. |
| `t.post{...}`, `t.read(member, group, through)`, `t.holding(member, group, {...})`, `t.busy(participant, answer)`, `t.reach(in_reach)` | Change messaging. `t.post` with a Zeno author and `via_plugin` adds that plugin's unread post. `t.read` part way moves a member's first unread message. |
| `t.link(machine, up)` | Take a link down or bring it up. `zeno.machines()` lists the machine as `unreachable` or `current`, even without panes on it. When the link is down, mirrored panes become `unreachable`, holdings from that machine become `stale`, and a try for it waits unsent until the link is back or its deadline ends it. |
| `t.emit(name, value)` | Another plugin's event, `plugin.<id>.<namespace>.<name>`. It cannot forge a daemon's observation. |
| `t.drop_observations(n)` | Lose the next `n` observations and deliver `resync`, as a full queue does. |
| `t.handoff()`, `t.handoff_refused()` | Quiesce, export, and either load a fresh `Runtime` from the import or resume this one (section 8.2). |
| `t.advance(duration)` | Move the clock, run every timer that comes due and end every try whose deadline passes. |
| `t.file_fixture(path, [content])` | Create or replace a file in the fake filesystem. The clock sets its modification time. Omit content to remove the file. |
| `t.exec_fixture{...}` | Queue the next exec result. Set `at` to a duration from launch, and set any of `exit_code`, `signal`, `stdout`, `stderr` and `timed_out`. An empty result exits zero immediately. |
| `t.exec_requests()` | Read every exec request the fake host received in order, with `argv`, `cwd`, `env`, and `timeout_ms`. |
| `t.config{...}`, `t.pane_config(pane, {...})` | Set the plugin's settings. |
| `t.expect_intent{...}`, `t.expect_no_intent()`, `t.intents()` | Assert on what the plugin asked for since the last assertion. |
| `t.canvas_events()` | Read the canvas events the plugin emitted, in order. |
| `t.canvas_steps()` | Read the steps `zeno.canvas.reload`, `back` and `forward` asked for, in order, as `{ pane, step }`. |
| `t.opened_urls()` | Read the URLs `zeno.open_url` opened, in order. A refused URL is left out. |
| `t.expect_cancel(operation)`, `t.cancels()` | Assert on what the plugin cancelled since the last assertion. |
| `t.answer_post(operation, { answer \| reply })` | The person answers the tracked post under `operation` with an option or their own words. The runtime delivers `msg.answered`. |
| `t.finish(which, outcome, [why])` | End a try, delivering `intent.ended`. `which` is an operation, a submission number or an intent `t.expect_intent` returned; `why` is a reason or a table of `reason`, `guard`, `step`, `message`, and on a `done` ending `pane`, `callsign` and `revision`, or `id`, `listen` and `url` for a forward. A `zeno.pane.call` ends with the method's `result` and with a `revision` that is text, such as `"a.4"`. A try that ended `no_answer` delivers no event; `pane:intent` then reads the ending given. |
| `t.posted()`, `t.records()`, `t.decorations(pane)`, `t.logged()` | Read what the plugin published. |
| `t.restart([downtime])` | Restart with the same store and a new daemon instance. The clock advances by the optional duration while the daemon is down. Each pane's `context_generation` rises once. |
| `t.run_action(name, args)`, `t.run_command(argv)` | Invoke as a person would. |

Every fixture call changes the fake host's world and delivers the observations a daemon would
send for that change, together and in the daemon's order. A test cannot put the snapshot and the
events out of step, except through `t.drop_observations`. Each `t.case` runs in a fresh `Runtime`
with an empty store and the clock at a fixed start.

The command prints one line per case, exits 1 on a failure, and takes `--json`. The same runner is
a library, `zeno_lua::testing`, so a Rust test in `crates/zeno-lua` runs every built-in
plugin's `tests/` in the gate.

### 15.3 How a port keeps its feature's tests

`lua-agent-plugins` says a port never weakens tests. Each feature has two kinds today, and each has
a home after the port:

| Today | After the port |
|---|---|
| Unit tests that call a pure `judge` with explicit times: `parents.rs`, `stalls.rs`, `compaction.rs`. | The same cases as `tests/*.lua` for the plugin, driving the fake clock. Each Rust case that is removed names the Lua case that replaced it in the port's commit. |
| Integration tests against a real daemon and a fake agent: `tests/daemon/compactions.rs`, `doorbell.rs`, and the cases in `linked.rs` that cover a helper's pair group, a busy parent elsewhere and a stall across machines, among them `a_stall_on_the_far_machine_is_told_in_a_group_kept_on_the_near_one`. Handoff cases too. | Unchanged in what they assert. They run against the daemon with its built-in plugins loaded, which is the default. Timings they shrank through `ZENO_DAEMON_*_MS` are pushed as plugin settings: `zeno_harness::Daemon` gains `start_with_plugin_settings`. |
| The `--claude-code`, `--codex` and `--agy` tiers compacting through the daemon. | Unchanged. |

The offline runner covers the decisions a plugin makes. It does not replace a test whose subject
is two real daemons or a real handoff, and none of those moves to Lua. Each port's commit lists
which Rust case each Lua case replaced and which Rust cases stayed because their subject is Rust.

New with the runtime: a hostile plugin beside a healthy one (an endless loop, an endless loop
inside `pcall` and inside a coroutine, a store filled to its cap, an allocation past the memory
cap), an unanswered carried intent beside a local timer that must still fire, a timer due during a
handoff that commits and one that is refused, an orderly stop with a dirty store, a full
observation queue, a report that changes facts and session together, the largest allowed plugin
state across a handoff and in an API snapshot, and repeated, overlapping, interrupted and refused
pushes. Also a daemon integration test per primitive (an observation reaches a listener,
an intent's guards refuse it, the store survives a restart and a handoff, a broken plugin trips the
breaker and the pane's state still reads), and a contract that a daemon started with
`--no-scripts` and a broken `init.lua` behaves as one with none.

## 16. Reference documentation

`zeno docs plugins` prints the Lua reference from `crates/zeno-lua/src/reference.rs`.
Each release keeps that output in `corpus/lua-baseline/reference.md`. The gate checks the
catalog against what the runtime registers, the API schema and the previous release.

Compaction, helpers and the budget fixture exercise the catalog in the gate. The budget fixture
checks a limit, a decoration, a published record and a per-pane action. The watch and interactive
banner from the budget example in [the contracts design](contracts.md#83-budget-a-plugin-somebody-else-might-write)
depend on their own producers.

## 17. Wire formats

Field numbers are the builder's to assign. Names, types and the version each needs are fixed here.

### 17.1 Daemon protocol, 1.20

```proto
// SessionRequest
message SetPlugins {
  repeated PluginSource sources = 1;
  // The [plugins] and [lua] tables, and every scoped plugins.* table, as one JSON object.
  string settings_json = 2;
  // Who pushed: the app's machine name, for `zeno plugin status`.
  string pushed_by = 3;
}
message PluginSource {
  PluginSourceKind kind = 1;      // PACKAGE, LOCAL, USER. BUILTIN is never pushed.
  string name = 2;
  string package = 3;             // for PACKAGE: the package and its pinned commit
  repeated PluginFile files = 4;
}
message PluginFile { string path = 1; bytes content = 2; bytes sha256 = 3; }

message PluginsLoaded { repeated PluginStatus plugins = 1; }   // the answer, and `plugin.status`
message PluginStatus {
  string name = 1; string version = 2; PluginSourceKind source = 3;
  PluginHealth health = 4;        // RUNNING, DEGRADED, STOPPED, NOT_LOADED, DISABLED, SHADOWED
  string problem = 5;             // one sentence, empty while RUNNING
  uint32 listeners = 6; uint32 timers = 7; uint32 actions = 8; uint32 commands = 9;
  uint64 memory_bytes = 10; string shadows = 11;
}

message RunPluginAction {
  string action = 1; string args_json = 2; optional string pane = 3;
  PluginCaller caller = 4;        // OMNI, KEY, CLI, API, PLUGIN, CANVAS
  bool interactive = 5;           // the sender can answer a PluginPrompt on this connection
  uint64 invocation = 6;          // the sender's, echoed in PluginPrompt
}
message RunPluginCommand {
  repeated string argv = 1; string cwd = 2; optional string pane = 3; bool json = 4;
  bool interactive = 5; uint64 invocation = 6;
}
message PluginOutcome { string stdout = 1; string stderr = 2; int32 exit = 3; string json = 4; }

message ListPlugins {}            // answered with PluginsLoaded
message ListPluginActions {}      // answered with PluginActions
message ListPluginCommands {}     // answered with PluginCommands
message PluginActions { repeated PluginActionSpec actions = 1; }
message PluginCommands { repeated PluginCommandSpec commands = 1; }
message PluginActionSpec {
  string id = 1;                  // "<plugin>.<name>"
  string title = 2;
  PluginPaneUse pane = 3;         // NONE, OPTIONAL, REQUIRED
  repeated PluginParam args = 4;
}
message PluginCommandSpec {
  string name = 1; string plugin = 2; string summary = 3;
  repeated PluginParam flags = 4;
  repeated PluginParam args = 5;  // positional, in order
  repeated PluginCommandSpec subcommands = 6;
}
message PluginParam {
  string name = 1;
  PluginParamType type = 2;       // STRING, INT, NUMBER, BOOL, DURATION, TIME, PANE, ENUM
  repeated string values = 3;     // for ENUM
  bool required = 4; optional string default_json = 5; string help = 6;
  bool repeatable = 7;            // a flag that may be given more than once
  bool variadic = 8;              // the last positional, taking every word left
}

message ControlPlugins {          // answered with PluginsLoaded
  oneof what {
    string reload = 1;            // a plugin's name, or empty for all
    string disable = 2; string enable = 3;
    bool disable_all_user = 4;
    string forget = 5;            // deletes a removed plugin's store file
  }
}

message SetPanePluginSetting {
  string pane = 1; string plugin = 2; string key = 3; optional string value_json = 4;
}
message AnswerPluginPrompt {
  uint64 prompt = 1; uint64 invocation = 2;
  oneof answer { string picked = 3; string text = 4; string cancelled = 5; }
}

// Event, sent only on the connection that sent the invocation
message PluginPrompt {
  uint64 prompt = 1; uint64 invocation = 2; string plugin = 3;
  PluginPromptKind kind = 4;      // PICK, INPUT
  string title = 5; repeated PluginPromptItem items = 6; string placeholder = 7;
}
message PluginPromptItem { string id = 1; string label = 2; string detail = 3; }

// Pane
StateSource state_source = <n>;                 // HOOK, SCREEN, PROCESS, OSC7501, LINK
repeated Decoration decorations = <n>;
map<string, string> plugin_settings = <n>;      // "<plugin>.<key>" to a JSON value; the pane's own

message Decoration {
  string plugin = 1; string key = 2; DecorationKind kind = 3;   // BADGE, SUBTITLE, STATUS
  string text = 4; Tone tone = 5; optional uint32 progress_percent = 6;
}

// Handoff.Session
uint32 plugin_states = <n>;            // how many PluginState messages follow

// Handoff: a message of its own per plugin, after Session
PluginState plugin_state = <n>;
message PluginState { string plugin = 1; bytes json = 2; }

// PaneRequest.Compact and .Clear, as the CLI's flags send them. The daemon maps them onto
// `expect`, `unless` and `operation`.
Guards guards = <n>;   // expect_session, expect_no_session, expect_context, unless_pending,
                       // operation, cancel

// The stored message, and its copy on the link
string via_plugin = <n>;               // every message a plugin posted
PluginBanner banner = <n>;             // a banner's identity (section 17.2)

// PeerFrame: what a member's daemon tells its group's home (section 9)
MemberHolding member_holding = <n>;
message MemberHolding {
  string group = 1; string member = 2; string pane = 3;
  bool holding = 4;               // false: the member holds nothing, and the rest is unset
  uint64 first = 5; uint64 first_at_ms = 6; repeated string authors = 7; bool woken = 8;
  WakeState wake = 9;             // NONE, PENDING, RUNG, UNSENT, HELD
  string held_reason = 10; bool can_ring = 11;
  PromptRead prompt = 12;         // EMPTY, COVERED, UNREADABLE
  bool parent_will_hear = 13;
  optional PaneClosed closed = 14;   // by, at_ms, ms_ago (the receiver places the close by its age)
  uint64 epoch = 15;              // raised each time the link comes up
}
message MemberHoldingsEnd { uint64 epoch = 1; uint32 count = 2; }   // also a PeerFrame

// PeerFrame: a try of a verb for the receiving machine, its cancel, that it was taken up there,
// and how it ended
// (section 4.5)
VerbTry verb_try = <n>;         // use_id, try_number, deadline_at_ms, left_ms, caller, by_plugin,
                                // expect, unless, and the verb with its fields
VerbCancel verb_cancel = <n>;   // use_id, try_number, deadline_at_ms, left_ms
VerbAdmitted verb_admitted = <n>;   // use_id, try_number, standing, already
VerbEnded verb_ended = <n>;     // use_id, try_number, outcome, reason, guard, step, already

// PeerCall.Zeno: a plugin's post, under its use's id (section 6.2)
optional MsgRequest.Operation operation = <n>;
```

`version.rs` in `zeno-daemon-proto` gains `pub const PLUGINS: u32`, and the client refuses each of
these locally against an older daemon through `too_old`. An action or a command for a pane
elsewhere travels as an API request over `ApiFrame`. `MemberHolding` and `MemberHoldingsEnd` are
new peer frames, sent only to a peer at `PLUGINS` or later, and the three verb frames only to one
at `VERBS` or later: an older one would drop them unread (section 9 says what that pair loses).

Protocol 1.23 (`version::LUA_SCRIPTS`) adds three session requests. `RunLua { source, chunk_name,
pane, timeout_ms, json }` runs a chunk once and answers `lua_ran`, a `PluginActionOutcome` whose
`stdout` is what it printed and whose `json` is what it returned; a chunk ended at its timeout
answers with exit 5. `WatchLua { name, source, owner_pane, ttl_ms }` loads an ephemeral plugin and
answers its `PluginReport`, which gains `owner_pane` and `expires_at_ms`. `StopPlugin { name,
all_ephemeral }` stops one or all of them and answers the plugins left. A daemon being replaced
refuses all three.

### 17.2 MIP-10 API

Replaced by [`contracts.md`](contracts.md), section 6.

### 17.3 The shell seam (`proto/zeno.proto`)

`RosterPane` and `PaneStateChanged` gain `repeated Decoration decorations`. `Banner` gains `string
via_plugin`, the plugin named in the message's `PluginBanner`. Two messages carry a prompt to the
omni bar and its answer back, shaped as `PluginPrompt` and `AnswerPluginPrompt` above, and the core
gives each the window that sent the invocation. A request carries `RunAction { action, args_json,
pane }` from the omni bar or a keybinding, and the core fills in `caller`, `interactive` and
`invocation`.

`RunLua` carries `zeno lua` from a pane on an SSH machine, which can dial its own daemon and
no other: the window asks the daemon named, or the first on its own machine, and answers `LuaRan`
or, for `--watch`, `LuaWatched`.

### 17.4 Files

| Path | Holds |
|---|---|
| `<data>/plugins/<name>/` | Built-in plugins, in the daemon's data directory. |
| `~/.zeno/daemon/<install>.plugins/state/<plugin>.<source>.json` | Each plugin's store (section 8.1). |
| `~/.zeno/daemon/<install>.plugins/code/` | Pushed plugins and `manifest.json` (section 10.2). |
| `~/.zeno/plugins/<name>/` | A person's own plugins, on the machine the app runs on. |
| `~/.zeno/init.lua` | The `user` plugin. |
| `~/.zeno/panes/*.lua`, `*.toml` | The `user` plugin's pane types (section 5.4). |
| `~/.zeno/state/plugin-commands.json` | The CLI's cache of command specs (section 14.2). |

## 18. The run log

Every record names the plugin. Warn and error records carry `impact` and `check`, as the daemon's
other warnings do.

| Event | Level | Fields beyond `plugin` and `source` |
|---|---|---|
| `plugin.loaded` | info | `version`, `listeners`, `timers`, `actions`, `commands`, `took_ms` |
| `plugin.load_failed` | error | `error`, `at` (file and line) |
| `plugin.not_loaded` | warn | `reason` (`needs_api`, `shadowed`, `disabled`, `store_newer`) |
| `plugin.unloaded` | info | `why` |
| `plugin.pane_type.refused` | warn | `type`, `error` |
| `plugin.handler.error` | warn | `handler`, `kind`, `error`, `at`, `failures` |
| `plugin.handler.timeout` | warn | `handler`, `limit` (`instructions` or `wall`), `failures` |
| `plugin.handler.disabled` | error | `handler`, `failures`, `last_error` |
| `plugin.memory_exceeded` | error | `limit_bytes` |
| `plugin.intent` | info | `intent`, `operation`, `pane`, `submission`, `outcome` |
| `verb.ended` | info | `caller`, `operation`, `use`, `submission`, `intent`, `outcome`, `reason`, `guard`, `step` |
| `verb.rate_limited` | warn | `plugin`, `intent`, `pane` |
| `plugin.resync` | warn | `dropped` |
| `plugin.timer.dropped` | warn | `key`, `attempts`, `error` |
| `plugin.action` | info | `action`, `caller`, `pane`, `exit`, `took_ms` |
| `plugin.command` | info | `command`, `pane`, `exit`, `took_ms` |
| `plugin.slow_handler` | warn | `handler`, `at`, `cpu_us`, `slow_handler_ms` |
| `plugin.exec.started` | info | `exec_id` |
| `plugin.exec.ended` | info | `exec_id`, `duration_ms`, `ok`, `exit_code`, `signal`, `reason` when available |
| `plugin.exec.timeout` | warn | `exec_id`, `duration_ms` |
| `plugin.spawn.started` | info | `spawn_id` |
| `plugin.spawn.stopped` | info | `spawn_id`, `reason` |
| `plugin.spawn.exited` | info | `spawn_id`, `exit_code`, `signal`, `reason` when available |
| `plugin.exec.login_resolved` | info | `duration_ms` |
| `plugin.exec.login_unresolved` | warn | `duration_ms` |
| `plugin.eval` | info | `script`, `pane`, `exit`, `took_ms` |
| `plugin.ephemeral.loaded` | info | `owner_pane`, `expires_at_ms` |
| `plugin.ephemeral.expired` | info | `why` (`ttl`, `pane_closed`) |
| `plugin.ephemeral.stopped` | info | `why` (`asked`, `shadowed`) |
| `plugin.rate_limited` | warn | `what`, `limit` |
| `plugin.observations.dropped` | warn | `dropped`, `queued` |
| `plugin.store.corrupt`, `.write_failed` | warn | `path`, `error` |
| `plugin.push.accepted`, `.refused` | info, warn | `pushed_by`, `plugins`, `bytes`, `reason` |
| `plugin.print`, `plugin.<id>.<event>` | info or as called | What the plugin wrote. |

The code of a pane's type logs these, in Lua or as a program. Each has `pane`, `type` and `run`, a number
that goes up whenever the code stops:

| Event | Level | More fields |
|---|---|---|
| `daemon.type.started` | info | |
| `daemon.type.restarted` | info | |
| `daemon.type.stopped` | info | `pane_closed` |
| `daemon.type.failed` | warn | `plugin`, `source`, `why` |
| `daemon.type.slow_key` | warn | `total_ms`, `waiting_ms`, `handler_ms`, `draw_ms`, `sending_ms` |

`daemon.type.started` is the first start since the daemon began or the pane was made. Code that failed logs
`daemon.type.stopped` only when it is started again or its pane closes.

`daemon.type.slow_key` is for a key that took over 50 ms, and never says which key. `waiting_ms` is the time
before the code came to it, `handler_ms` the time in the key's function, `draw_ms` the time in `draw`, and
`sending_ms` the time to give the pane its rows. A program is not asked to draw, so its `handler_ms` ends with
its first `update` whose `handled` covers the key, and `draw_ms` is the time Zeno took over that update.
When one update handles several keys, only the first of them is logged.

An exec that times out produces both a timeout record and an ending with the same `exec_id`.
Exec records describe the job's timing and result without recording its arguments, environment,
input or output.

The daemon logs each handler's first slow step per plugin load. Status counts every slow step.

A command's arguments and an action's `args` are not logged: a prompt given to a plugin's command
is the kind of text the run log promises not to hold. Neither is the code `zeno lua` was given.
An ephemeral plugin lost to a handoff logs nothing: the daemon being replaced cannot know the
handoff will succeed. `plugin.handler.*` is logged for the first failure
and each one that changes the breaker's state, not for every failure of a handler on a 1-second
timer.

`zeno plugin logs` reads these back by their `plugin` field. A daemon keeps only its last
thousand records in memory for a follower, a few minutes on a busy one, so the history comes from
its log file and the one rotated before it, read by the daemon itself (`ReadPluginLog`, protocol
1.21), which also reaches a daemon on another machine. `--follow` then follows the log as
`FollowLog` does, leaving out what the history already printed.

## 19. `zeno plugin`

Run `zeno plugin check <path>` after editing a plugin, then reload and inspect its state with
`zeno plugin list` or `zeno plugin status <name>`.

| Command | |
|---|---|
| `zeno plugin list` | Every plugin on every attached daemon, with its summary, health, source and what it shadows. |
| `zeno plugin status [name]` | Health and the problem sentence, counts of handlers, memory, who pushed, disabled handlers with their last error. `--json`. |
| `zeno plugin show <name> [--daemon <id>]` | Manifest, registrations and Lua files from the daemon running the plugin. `--json`. |
| `zeno plugin reload` | Reload the window's configuration, wait for plugin loads and exit 1 if any fails. |
| `zeno plugin reload --from-disk [name] [--all]` | Read the plugins from this machine's disk and push them, and no schedules. Prints each plugin that did not load, or only `name`, as `<file>:<line>: <message>` and exits 1. |
| `zeno plugin stop <name>`, `stop --all-ephemeral` | End an ephemeral plugin, or all of them. `--daemon <id>` selects one daemon. |
| `zeno plugin disable <name>`, `enable <name>`, `disable --all-user` | Until the daemon restarts. |
| `zeno plugin set [--pane P] <plugin>.<key> <value>`, `--unset` | A pane's own setting. |
| `zeno plugin forget <name>` | Delete a removed plugin's store file. |
| `zeno plugin logs [name]` | Section 18's records of one plugin or all, from each attached daemon's log file, newest last. `--follow`, `--level`, `--daemon`, `--lines`, `--json`. |
| `zeno plugin check <dir>`, `zeno plugin test <dir> [TEST]...` | Section 15. No daemon. |

`zeno lua` is a core verb beside it (section 5.3): `zeno lua [-e CODE | FILE | -]` runs code
once, and `--watch` loads it as an ephemeral plugin. Both go to the workstation's daemon from any
pane; `--here` names the daemon of the pane's own machine and `--daemon <id>` any other.

## Native overlays

Publish from a handler with `ui.overlay(key, spec)`. A successful call returns the card's
generation and a private response handle. A refusal returns `nil, reason, detail` and keeps the
previous card. `reason` is a word to act on, such as `invalid`, and `detail` a sentence saying what is
wrong, such as `at.role window.chrome needs window or tab to locate its window`. The plugin's log has
both as `plugin.overlay_refused`, once until the refusal changes. `busy` and `stale` pass on their
own and are not logged. The key belongs to one plugin load. `ui.remove_overlay(key)` withdraws it.
The daemon clears cards when their publisher reloads or stops.

```lua
local generation
zeno.on("pane.opened", function(e)
  generation = ui.overlay("ready", {
    at = { role = "pane.header", daemon = zeno.machine.daemon, pane = e.pane },
    card = { title = "Ready", actions = { { id = "hide", label = "Hide" } } },
    ttl_ms = 5000
  })
end)
zeno.on("ui.feedback", function(e)
  if e.key == "ready" and e.generation == generation and e.button == "hide" then
    ui.remove_overlay("ready")
  end
end)
```

Use `at.role = "window"` or `"pane"` with `at.position` to put a card inside its container.
Use a pane, sidebar, tab or window control role with `at.side` to attach a card beside it. With
`at.side = "auto"`, a card attached to a pane or its header uses space outside the pane's body when
there is room. A pane target takes its daemon and pane ID or callsign. A remote daemon accepts
only its own pane and row targets.

Since Lua API 0.12, `at.role = "message"` points at one message wherever the window shows it: its
banner, its line in a conversation on screen, or its group's card under Needs You in the sidebar.
Name the `window` or `tab` to draw in, and give `at.group` and `at.number`, which `msg.posted` carries
as `e.group` and `e.entry.number`, with the group's home as `at.daemon`: `zeno.machine.daemon` when
`zeno.group(e.group).owned`. While the window shows the message in
none of those places, the card is `suspended`. It takes no `observe`. An app from before the role
refuses the card.

`ttl_ms` sets an expiry. Card bodies take either `text` or
`markdown` and can carry up to four immediate `actions`. A card can also ask: `choices` offers up to six answers,
each `{ id, label, recommended }` with at most one recommended, and `composer = { placeholder,
submit }` adds a field for a note and a button labeled `submit` (default "Send"). Observed workspace
effects require a later overlay feature.

Zeno decides how large a card is. One attached to a target, or in the middle of the window, is drawn
larger than one in a corner or along an edge, and a card widens to keep short lines of code whole.
Where the window has no room for the larger size, the card takes the smaller one.

What the person sends arrives as `ui.feedback` with `signal = "submitted"`, the `choice` id they
picked if any, the `text` they wrote, and a `submission` id. A submission counts as delivered once
a listener runs, and as refused when none does. Until then the window shows it as sending and
keeps the person's words; a refused one stays there for them to retry, and a retry with unchanged
words carries the same `submission` id.

```lua
zeno.on("ui.feedback", function(e)
  if e.key == "cache" and e.signal == "submitted" then
    ui.remove_overlay("cache")
    -- act on e.choice ("keep" or "clear") and e.text
  end
end)
```

Only the owning plugin receives `ui.feedback`. Use `key` and `generation` to match the
publication that received the event. `resync` means some events might have been lost. A
workstation plugin that holds a response handle can call `ui.respond(handle, generation, button)`
to deliver a script-origin button response.

A workstation `zeno.link_rule` can use `preview = { pin = true, overlay = spec }`. Set
`spec.at.role` to `terminal.match`. The terminal supplies the match when the pointer reaches it.
Only the card's title and body can use capture templates. Pinning keeps the card after Cmd-click
and puts the rule's Open or Run action on the card.

Since Lua API 0.11, `preview` can be a function that loads the card when the pointer rests on a
match, such as an issue's title and status:

```lua
zeno.link_rule {
  id = "issue", pattern = [[REF-([0-9]{1,7})]], url = "https://tracker.example/issues/$1",
  preview = function(ctx)
    local ran = zeno.exec({ "tracker", "show", "--json", ctx.args.captures[1] }, { timeout_ms = 5000 })
    if not ran.ok then error("tracker failed") end
    local issue = zeno.json.decode(ran.stdout)
    if not issue then return nil end
    return { title = issue.title, status = issue.status, body = { text = issue.assignee } }
  end,
}
```

**The function runs with no click, on text that any program's output can contain.** Printing a
matching line and having the pointer cross it is enough. Treat `ctx.args.match` and
`ctx.args.captures` as untrusted: keep the pattern as narrow as the ID it names, so that a capture
cannot start with `-` and read as an option, and pass each capture to `zeno.exec` as an argument of
its own, as above. Never build a shell string from one. Have the function only read, since the
person asked for nothing.

The function gets the `ctx` of a link action, with `ctx.caller == "hover"`. It can wait on
`zeno.exec`. `ui.pick`, `ui.input`, `ui.confirm`, `zeno.window.screenshot`, `zeno.canvas.screenshot` and
`zeno.canvas.scroll` raise. It returns a card with a `title`, `body`, `tone`, `status` or `shortcut`, or nil when it has nothing to
add. A `$1` in that card is literal text.

A table takes the same function as `load`, for a rule that also pins its card, places it, or
chooses what shows first:

```lua
preview = {
  load = function(ctx) ... end,
  pin = true,
  cache_ms = 300000,
  overlay = { at = { role = "terminal.match", side = "above" }, card = { title = "Issue $1" } },
}
```

| What happens | What the card shows |
|---|---|
| The pointer reaches the match | `overlay`, or the matched text when there is none, with the status "Loading…" unless the card sets one |
| The pointer has rested for `[plugin_ui] link_preview_delay_ms` (150) and the function returns a card | that card |
| The function returns nil | `overlay` as the rule wrote it |
| The function raises, returns a card Zeno refuses or one past `max_card_bytes`, or takes longer than 8 seconds | `overlay` with the status "Preview unavailable" |

A loaded card is kept for `cache_ms` milliseconds and drawn at once for the same match in the same
pane. The default is 60000, the most is 3600000, and 0 keeps nothing. A change to plugin code or
settings drops every kept card, and a failure is never kept. The window has at most four loads
under way, and a fifth starts when one ends. A load whose pointer has left still finishes and its
card is kept, but nothing is drawn. A function that keeps failing is turned off until its plugin is
reloaded, as an action is. A card Zeno refuses and a load that takes too long count as failures. The
error for a refused card does not quote it, since the card may hold text from the terminal.

Offline plugin tests can load a preview with `t.link_preview(rule, { match = text, captures = list })`,
which returns what `t.run_action` does with the card in `json`. They can inspect live publications
with `t.overlays()`, activate a button with `t.overlay_action(key, button)` and deliver presentation
feedback with `t.overlay_feedback(key, { signal = "visible", window = id })`. Advance the test clock
to expire a card and use `t.reload()` or `t.restart()` to exercise the publisher's lifetime.

## 20. Building it

### 20.1 Order

Each step is a card. Steps 1 to 4 are the runtime and have no card yet. The rest exist or are named.

1. **`zeno-lua` on its own.** The `mlua` cross-build proof, the sandbox, budgets, the breaker,
   `Clock`, `PluginStore` in memory, the loader, `zeno.on`, timers, the store API, the test
   library, `zeno plugin check` and `test`. No daemon change. Ends with a toy plugin's tests
   passing in the gate.
   **Built**, as `crates/zeno-lua`, with the toy plugin in its `tests/plugins/toy`. It differs
   from the signatures of section 4.2 in these ways, each of which step 2 builds on: `Clock` has
   `utc_offset_s`, for `os.date` and a command's `time` argument; `Observation` has `to`, naming the one plugin it is for, and `name`, the full name of
   a `plugin.<id>.<namespace>.<name>` event; `World` lists the closed panes that can still be reopened, and
   its machine has a `home`; a handler's snapshot is taken at its first read; and an event from
   `zeno.emit` reaches the other plugins inside the runtime, with a chain cut off at 256. A
   tripped breaker shows in `status()` and the log, and its banner waits for step 9. `./dev` does
   not run `check` over `plugins/` yet, because no built-in plugin exists until step 2.
2. **The daemon hosts it.** The worker, observations from `Session::emit` and messaging, the pane
   and messaging facts, `state_source`, the file-backed store and its handoff, built-in plugins in
   the data directory, `zeno plugin list`, `status`, `disable`, the run log events. Protocol 1.21.
   **Built**, in `crates/zeno-daemon/src/plugins/`, on protocol 1.20, which has not shipped. It
   differs from the sections above in these ways. The requests are `ListPlugins`,
   `PluginStatus`, `DisablePlugin`, `EnablePlugin` and `ForgetPlugin`, each its own field, in
   place of `ControlPlugins`; `zeno plugin enable` and `forget` exist already. Observations are
   worked out by comparing each pane's record with the one last told, so `pane.facts` comes on
   a change of facts rather than on every report, and only `pane.opened`, `.closed`,
   `.forgotten`, `.state`, `.facts`, `.agent`, `.session`, `.unread`, `.moved`, `msg.posted`,
   `msg.read`, `resync` and `daemon.started` are sent. The pane's `context` generation and
   `MemberHolding` came with step 3.
   `Host::submit` refuses every intent with `unsupported`, and records and decorations reach no
   client.
3. **Intents.** `Compact`, `Clear`, `Post`, `TellMaker`, `TellPerson`, `WakeAgain`, `CloseOrphan`
   and `TypeWhenReady`, each with `operation`, `expect` and `unless`, `pane:cancel`,
   `intent.ended`, the thread that carries them, and `MemberHolding` between machines.
   **Built**, on protocol 1.20 and API 0.8, neither shipped. It differs from the sections above
   in these ways. Welcome lists `pane.guards` in `features.options` and `pane.context_generation`
   and `msg.post.via_plugin` in `features.fields`. The `verbs` thread calls the session directly
   for `TypeWhenReady` and `CloseOrphan`, so these take no daemon protocol `PaneRequest` arm. A
   person's compaction outranks a plugin's: while any compaction, clear or follow-up is queued a
   plugin's is refused `pending`, and a person's or a program's ask replaces what is queued, which
   ends `superseded`. `Cause` names no plugin, since the API has no event field for one, so the
   run log names it (`daemon.compact.asked`, `verb.ended`). An intent with a `then` ends once, at
   the step it reached. The per-pane limit of 4 a minute counts each plugin's intents separately.
   A `Post` naming no group goes to its one recipient's own group. A post for a group kept on
   another machine is refused `unreachable` unless that machine speaks 1.20, since an older one
   would post it without its answers, urgency and plugin. A `Post` naming no group, or a guarded
   one, about a pane on another machine is sent to that machine's daemon as a try, which checks
   the guards and posts. Every other intent about a pane on another machine is sent
   to that machine's daemon as a try, with its guards, and a program's request is sent the same
   way. An episode guard compares the episode's `number`, given alone or in a table with the
   episode's other fields, and never `since_ms`. The plugins see the panes mirrored from linked
   machines, with `owned = false`, but no observation about one is sent yet. Submission numbers and
   `MemberHolding` epochs are taken from the clock, so a restart or a successor never reuses one.
   What members hold is worked out only while a plugin runs here or a linked machine that keeps a
   group with members here speaks `PLUGINS`. Besides section 6.2's reasons, an intent can be
   refused with `invalid`, for a line or post the daemon will not send, and `no_group`.
   `pane.block_since_ms` dates the pane's current dialog, which a Return or Esc at the dialog
   keeps. If a resumed agent first appears blocked, the timer starts when the daemon observes it.
   `busy` stays unknown, and `TellPerson`'s `key` is only logged until banners
   (step 9).
4. **Settings and pushed code.** `[plugins]`, `[lua]`, scoped resolution, `SetPlugins`, the cache,
   `init.lua`, reload, `zeno plugin set`, the version checks.
   **Built** in part, after step 5, on protocol 1.20, which has not shipped. `SetPlugins` is
   answered with `Plugins`, as `ListPlugins` is, rather than `PluginsLoaded`, and its plugins are
   `PushedPlugin`s. A plugin whose files a push leaves the same goes on running and is given its
   settings; only the others load. `settings_json` holds the settings placed as `config.toml`
   places them - `plugins`, `harness`, `directory` and `lua` - and the daemon resolves each key
   for each pane: the pane's own value, which `zeno plugin set` gives it and its record keeps
   (`Pane.plugin_settings`), then the longest directory, then the harness, then the root
   (`plugins/settings.rs`). The app checks each key and its value against the `plugin.toml` of the
   built-in plugins in its daemon's data, of the installed packages' and of the local ones, and
   refuses the file for one nobody declares, as it does an unknown key; the daemon checks a
   pane's own value against the plugin it loaded. It pushes the packages' plugins, `init.lua` with
   the other `.lua` files, the `panes/` and the `tests/` beside it, the `plugins/` beside `config.toml` and the
   settings when it reads the file, and `ConfigWatcher` watches them. `[lua]` replaces the budgets
   of section 7.2, and a change to it loads every plugin again. A daemon older than `version::PLUGINS` is sent
   nothing, and `zeno window` and `zeno reload` say so. `zeno plugin status` names who
   pushed what runs. `--no-scripts` and `ZENO_NO_SCRIPTS=1` turn off every plugin that is not
   built in, as `disable --all-user` does.
5. **The compaction port** (`a_3B7OSXCYB`). Needs 1 to 4 and the pane facts card.
   **Built** before step 4, as `plugins/compaction/`, which `./dev` copies into the data directory
   as section 10.1 says. Its settings were at first the thresholds the daemon resolved from its
   own compaction rules; section 13's key move then made them `[plugins.compaction]`, and the
   rules, `SetCompactAt` and `SetCompactionRules`, went. It differs from the sections above in
   these ways. `pane.can` gains `compact_focus`,
   whether the compact line takes what to keep, which the nudge's wording needs. The decision is
   made on the plugins thread after the report is answered rather than inside it, and a change of
   threshold is judged at once rather than at the agent's next report. The current port follows
   section 8.1 of [the contracts](contracts.md). It remembers completed operations across a
   handoff. A restart raises every pane's context generation, so a pane past `nudge_at` is nudged
   once more after the agent reports its context. The gate checks every plugin in `plugins/` through a Rust
   test in `crates/zeno-lua` rather than with `zeno plugin check`, so a shipped plugin with
   no tests of its own fails it.
6. **Records, events and actions on the API** (`a_3B7OTP69P`), with `zeno action`.
   **Built** on daemon 1.20 and API 0.8. The control snapshot and its ordered events carry the
   runnable action list for the omni bar. All entry points use the daemon's Lua worker.
7. **Plugin CLI commands.** Built on daemon 1.20 and API 0.8.
8. **Decorations**. Built on daemon 1.20 and API 0.8. The shell draws badges, subtitles and statuses.
9. **Tracked posts and prompts.** With Lua API 0.8 and daemon 1.21, `zeno.post` can track a
   person's reply. The publishing plugin receives `msg.answered` on its daemon, even when a
   linked daemon keeps the conversation. `ui.pick` and `ui.input` require daemon 1.20.
   `ui.confirm`, and a `ui.pick` with `multiple` or with tables for options, require daemon and
   window 1.30. An action's handler is suspended on its question and resumed with the answer, and
   the question goes back to the control connection that ran the action. Up to 8 of a plugin's
   handlers wait at once, a reload ends them, and a connection that closes dismisses what it was
   shown. The window that ran the action shows it. An action carried to a linked machine cannot
   ask, so asking raises there (`docs/contracts.md`, section 5.9); a window never
   carries one, since it runs an action on the daemon that runs the pane.
   `zeno plugin test` drives both with
   `t.run_action(name, args, { interactive = true })`, `t.answer_prompt` and `t.dismiss_prompt`.
10. **Generated reference docs.**
11. **The wake plugin** (`a_3B65QbqKN`), since removed for `zeno schedule`.
12. **Helpers, stall notices, then group conversation policy** (`a_3B7OSzarP`).
    The `helpers` plugin judges helper notices and orphan timing on the helper's daemon.
    Rust supplies current facts and checks each action before it runs. A disabled or broken
    plugin leaves orphans open. Rust still marks them, makes them eligible for attention and
    reopens helpers with their parent. The `stalls` plugin
    judges held-up groups on their homes and long dialogs on their panes' owners. Rust still owns
    the read cursors, wake delivery and the one-notice-per-dialog guard. The `conversation`
    plugin declares the starting policy for new groups. The group's home validates and commits
    it before any post and applies it as a group policy.

Steps 6 to 10 do not depend on each other.

### 20.2 Left out of v1

- **A handler that waits.** Handlers run to completion and learn outcomes from later observations.
  Coroutine-style `await` over intents would read better and makes budgets, reload and tests
  harder. We add it when a plugin's code shows the need.
- **Plugins calling plugins.** They share events and actions only.
- **A general close intent.** Only an orphaned helper can be closed (section 6.2).
- **Typing without a Return.** `TypeWhenReady` always submits its line.
- **Network, files and processes.** A plugin that needs them drives a pane.
- **Doorbell timings as settings.** They are mechanism (section 3.4).
- **Reopening helpers with their parent in Lua.** It stays in Rust (section 3.2).
- **Per-plugin budgets.**
- **Merging two users' pushed plugins on one daemon.** The last push wins.
