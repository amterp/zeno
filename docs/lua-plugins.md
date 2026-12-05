# Lua plugins: the runtime and its primitives

A plugin is standard Lua 5.4 code that runs inside `muster-daemon` and decides what Muster does
across panes: when to compact an agent, when to tell a maker its helper is stuck, when to wake a
pane. This document specifies the runtime that loads plugins and the primitives they call, in
enough detail to build from. Nothing in it is built yet.

Five Fencil rulings fix the architecture, and this document specifies what they decided without
reopening it:

| Ruling | What it settles |
|---|---|
| `lua-agent-plugins` | Muster's own agent automations are rebuilt as shipped Lua plugins on user-facing primitives. Rust keeps per-byte work, readiness-gated typing, delivery, attribution and durability. A port never weakens tests. |
| `lua-runtime-placement-and-scope` | Lua runs in each pane's owning daemon. Listeners are `scope = "local"` unless they ask for `"all"`. Built-in plugins ship in the daemon data archive, user code is pushed over the daemon protocol and cached. State sits behind a `PluginStore` trait over atomic JSON files. Timers run on the daemon's clock. |
| `lua-ui-and-cli-surfaces` | Three UI slots (omni bar prompts, the banner, keyed pane decorations), custom API records and events, named actions, and plugin-declared CLI subcommands. Core CLI verbs stay in Rust and win. |
| `config-toml-and-init-lua` | Settings stay in `config.toml`, including `[plugins.<name>]`. `init.lua` holds code. Lua reads settings and never writes them. |
| `package-fetching-and-pinning` | One package manager fetches harness directories, plugins and themes. This document says only where a package's plugins enter the runtime. |

A sixth, `osc-7501-and-7577-adoption`, settles that every status event carries its source and how
the sources rank: hook report, then screen manifest, then OSC 7501.

Code is cited by file and identifier, not by line, so that a citation survives the edits around it.
Paths under `crates/muster-daemon/src/` are written from `daemon/`.

## 1. What has to be rebuilt

The primitives come from the four features the rulings name, not from a blank API. For each one
this section lists what it reads, what triggers it, what it times, what it remembers, what it does,
and which conditions make its actions safe. Section 2 is their union.

Three facts hold for all four, and each one constrains the design:

- **They share one thread.** `run` in `daemon/messages/doorbell.rs` parks, then calls
  `compact_nudges::look`, the doorbell's own `look` (which runs the compaction typist),
  `stalls::look`, `makers::look`, `waits::look` and `attention::look`, and sleeps for the shortest
  delay any of them returned. `Doorbell::nudge` is the only thing that wakes it early.
- **None of them has an injectable clock.** They read `Instant::now()` and `now_ms` in
  `daemon/messages/mod.rs` directly. Their unit tests pass explicit times to pure `judge`
  functions, and their integration tests shrink the timings through `MUSTER_DAEMON_*_MS`
  environment variables that only a debug build reads.
- **They all read one status type.** `muster_msg::Activity` (`Working`, `Blocked`, `Idle`,
  `Waiting`, `Stuck`) comes from `presence::activity`, which merges the pane's agent state, its
  declared wait and its unread input. None of the four looks at where the state came from, though
  the pane record has it as one boolean, `state_reported`.

### 1.1 Compaction

`daemon/compaction.rs` holds the per-pane state, `muster-core/src/compaction.rs` resolves
thresholds, `daemon/messages/compacts.rs` types the line through `daemon/messages/typist.rs`, and
`daemon/messages/compact_nudges.rs` posts the nudge.

| | |
|---|---|
| **Reads** | Context used, as a percent (`report.context_used`). Whether the report cleared the context or changed session. Whether the harness is compacting by itself (`PaneIo::compacting_by_itself`). The harness id and the pane's directory. The two thresholds, `compact_at` and `compact_nudge_at`, resolved per key from the pane's own setting, then the longest matching `[[directory]]`, then `[harness.<name>]`, then the root (`Placed::resolve`). Whether the harness can compact at all (`agent_compacts`). The manifest's compact and clear lines. |
| **Triggered by** | An agent's report (`Session::report`). A change of agent or directory. A person or agent asking (`PaneRequest.Compact`, `.Clear`). New rules from the config, a per-pane override, a manifest reload. The agent leaving the pane. A handoff arriving. Every doorbell pass, for typing and for posting the nudge. |
| **Times** | Nothing of its own: a threshold is crossed when a report says so. Typing reuses the doorbell's `QUIET` (3 s), `STILL` (500 ms), `MOVING` (5 s), `SETTLE` (1 s), `ANSWER` (5 s), `LOOK_AGAIN` (5 s) and `PRESSES` (6). |
| **Remembers** | `Compaction`: the line wanted and who wanted it (`Asked` or `Threshold`), a follow-up prompt, `crossed`, the last `used`, a nudge owed, `nudged`, `nudge_refused`. All in memory. Only `nudged` crosses a handoff. The typist's own bookkeeping is local to the doorbell thread. |
| **Does** | Types the compact line as `Input::Chore`, and the follow-up as `Input::Ring`. Presses Return again while the prompt holds only that line. Publishes `pending_compaction` on the pane record. Posts the nudge as `@muster` in the agent's own group (`tell_alone_as_muster`). Writes `daemon.compact.*` to the run log. |
| **Safe because** | A threshold fires once per crossing (`crossed`). An ask outranks a threshold: `crossed()` does nothing while something is wanted. No nudge while a compaction waits, none at or above `compact_at`, none to a harness that cannot compact. Typing needs the agent idle or waiting, no input for `QUIET`, a still screen, and a prompt that reads `AtPrompt::Empty`. A second look ends the attempt if anyone typed since. Wakes for the pane are held while it compacts. |

One gap the port has to close: `pane.compact` takes no expected session, has no guard against work
already pending, and carries no operation id (`compact` in `daemon/api/acting.rs`, `Compaction::ask`).
A second request replaces a person's follow-up. A plugin acts on a fact a moment old, so it would
hit this race more often than a person does. Section 6.2 gives the request its conditional form.

### 1.2 Helper monitoring

`daemon/messages/makers.rs`, with `busy.rs` for asking another machine whether a maker is busy.

| | |
|---|---|
| **Reads** | For each helper: its `Activity`, who typed its current turn (`TypedBy::Someone`, `Doorbell` or `Chore`), the turn's serial, a declared wait and when it began, when it became blocked, input its program left unread, when it last posted, whether any of its own helpers is at work, whether anybody asked it something since. For its maker: whether the maker's pane is on this machine, and whether the maker is busy. Whether the person can be reached (`human_in_reach`). Which helpers are closing and at rest. |
| **Triggered by** | Every doorbell pass. A maker's pane closing (`Session::orphan`, or `PaneRequest.MakerClosed` from another machine). A maker reopening. A handoff arriving. |
| **Times** | `SETTLE` 10 s before a need is told. `ESCALATE_AFTER_SETTLES` 180, so the person hears after 30 min. `waiting_limit` 10 min for a declared wait. `ASK_AGAIN` 1 min for a maker not found. `ASK_BUSY_AGAIN` 5 s and `ANSWER_STANDS` 10 s for busy answers. `NOTHING_DUE` 1 min as the longest sleep. |
| **Remembers** | `Makers` and a `Watch` per helper: since when it has worked, the `Need` it has and since when, what was told and for which stretch, what was escalated, what is held because the maker is busy, when to retry. In memory. `maker_told`, `block` and `wait_noticed` cross a handoff on the pane; nothing is on disk. |
| **Does** | Posts to the maker as `@muster` (`tell_maker`), routed to the group's home machine when that is elsewhere. Posts to the person (`tell_escalations`, and the orphan notice). Closes an orphaned helper once it is at rest (`Session::close_with_maker`). Reopens helpers with their maker. Asks other machines whether a maker is busy and who it is. Writes `msg.helper.*`. |
| **Safe because** | A need must hold for a settle before it is told. It is told once per stretch of work, per wait and per block. A busy maker is not told; the notice is held. A turn typed by a chore is not work. Escalation needs the person in reach. Closing rechecks "at rest" under the session lock. Nothing is looked at during a handoff. |

### 1.3 Stall notices

The built-in `stalls` plugin judges unread groups and long dialogs. Group watches run on each
group's home and long-dialog watches run on each pane's owner (section 9). Rust supplies wake,
activity and read facts, records pane closes, guards the actions and answers `muster msg who`.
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
| **Does** | Types into a pane (`PaneIo::queue` with `Input::Ring`, `Chore` or `TakeBack`). Runs a harness's wake command. Takes back a ring whose message was read. Sets `wake_held` on the pane record. Writes `msg.ring.*`. |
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
| A pane's maker, its helpers, whether it is quiet or hidden | fact | H S |
| A pane opened, closed (and by whom), orphaned, reopened | event | H S |
| What each group member is holding unread | fact, event | S |
| When a participant last posted, and whether it was asked something since | fact | H |
| Whether a participant is busy, on any machine | fact | H S |
| Whether the person can be reached | fact, event | H S |
| Settings resolved for one pane: pane, then directory, then harness, then root | fact | C |
| A delay, a repeating tick, and a timer that survives a restart | timer | C H S |
| State per pane and per plugin that survives a restart and a handoff | store | C H S |
| Compact or clear a pane's agent, on conditions, with a follow-up | action | C |
| Post a message as `@muster` to a participant or a group | action | C H S |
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
| That a person's ask outranks a threshold. It becomes the `unless_pending` guard on the request. | Resetting both flags when a session clears or switches, or the agent leaves. |
| Resolving a setting for a pane (`Placed::resolve`), generalized to any plugin's settings. | |
| `pending_compaction` on the pane record. | |

`Compaction` loses `crossed`, `used`, `nudge`, `nudged` and `nudge_refused`. `compact_nudges.rs`
goes, and `Session::past_compact_at`, `past_nudge_at` and `nudges_due` with it.

### 3.2 Helper monitoring

| Stays in Rust | Moves to the `helpers` plugin |
|---|---|
| Who is a helper and who made it. The orphan queue, and `close_with_maker` rechecking "at rest" under the lock. | The `Watch` state machine: which `Need` a helper has, the settle, told once per stretch, the retry. |
| Reopening helpers with their maker (`helpers-close-with-maker` and `reopened-maker-brings-helpers` are owner-level rulings about what happens, and no timing is involved). | When to escalate to the person. |
| `TypedBy` attribution for each turn. | Holding a notice while the maker is busy, and dropping it. |
| Asking another machine whether a maker is busy (`Busy`), exposed as a fact. | Every message's wording. |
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

**`crates/muster-lua`** is a new crate. It owns the `mlua` dependency, the sandbox, the Lua API,
the timer queue, the plugin loader, and the test runner. It depends on `muster-core` for the run
log and on nothing of the daemon's. It sees the daemon only through three traits it defines:
`Host`, `Clock` and `PluginStore`.

**`crates/muster-daemon/src/plugins/`** is a new module. It implements `Host` over `Shared`, owns
the worker thread, turns daemon events into observations, carries out intents, and holds the files.

We split it this way because `muster plugin check` and `muster plugin test` must run the real VM
with no daemon (section 15), and a crate the CLI can link without linking the daemon is what makes
that possible. It also keeps `mlua` out of `muster-core`, which the Swift shell links.

`mlua` is used with its `lua54` and `vendored` features, so Lua is compiled from source into the
binary and no machine needs a Lua installed. The first step of building the runtime is proving
that this cross-compiles for `x86_64-unknown-linux-musl` and `aarch64-unknown-linux-musl` under
the repo's `tools/zig`, the way mimalloc's C already does, and adding Lua and `mlua` (both MIT) to
`licenses/THIRD-PARTY.md`. We have not tried it. If it fails, nothing else in this document
changes, but the runtime card stops there until it is solved.

### 4.2 The traits

```rust
// crates/muster-lua/src/host.rs

/// Everything the runtime asks of whatever it runs inside: a daemon, or a test.
pub trait Host: Send {
    /// The panes, groups and machines as they stand. Called once before each handler runs.
    fn world(&self) -> World;
    /// What each group member holds unread. Asked for only when a handler reads it.
    fn holding(&self) -> Vec<Holding>;
    /// Whether a participant is busy, as far as is known now.
    fn busy(&self, participant: &str) -> Busy; // Busy, Free, Unknown
    /// Queues an intent and returns at once. Its outcome arrives as an `intent.done` observation.
    /// Fails only when the plugin's queue of intents is full.
    fn submit(&self, plugin: &PluginId, op: OpKey, intent: Intent) -> Result<(), Refused>;
    /// Queues a record, an event or a decoration and returns at once. Returns the cap it broke,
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

`SystemClock` and `FakeClock` both live in `muster-lua`. `FakeClock::advance(Duration)` moves both
readings together. The clock is for plugin timers only. The daemon's other clock reads, 173 direct
`Instant::now()` calls, stay as they are: retrofitting them is a separate change. (`docs/testing.md`
says "Injected clock" under its determinism rule, which the daemon does not have; that sentence
should be corrected or made true, and this design does neither.)

```rust
// crates/muster-lua/src/runtime.rs

pub struct Runtime { /* one Lua state per loaded plugin, the timer queue, the breakers */ }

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

    /// Runs every listener the observation is for, in layering order then registration order.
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

### 4.3 One state per plugin, one thread for all of them

Each plugin gets its own Lua state, and every state runs on one thread named `plugins`, one per
daemon.

A state per plugin is what makes the memory cap, the instruction budget and the circuit breaker
(section 7) belong to one plugin. With a shared state a leak in one plugin exhausts the cap for all
of them, and a plugin can read or replace another's globals. The cost is that plugins cannot call
each other's functions. They talk through events and actions, which the daemon can log and limit.

One thread makes the order of handlers deterministic: for one observation, plugins run in layering
order (section 5.2) and a plugin's listeners in the order it registered them. The offline tests
depend on that order. A thread per plugin would run a slow plugin beside a fast one, and we give
that up: a handler that reaches its budget delays the others by at most the budget.

The daemon has no async runtime, and this adds none. The worker is a loop over a channel:

```rust
// crates/muster-daemon/src/plugins/worker.rs

enum ToWorker {
    Observed(Observation),
    Completed(Completion), // intent.done, banner.answered, a prompt's answer: never dropped
    Quiesce { reply: Sender<Vec<(PluginId, Vec<u8>)>> }, // flush, stop, answer with the states
    Resume,
    Load { sources: Vec<PluginSource>, settings: Settings, reply: Sender<Vec<LoadReport>> },
    RunAction { action: ActionId, call: Call, reply: Sender<Outcome> },
    RunCommand { argv: Vec<String>, call: Call, reply: Sender<Outcome> },
    Ask { what: Asked, reply: Sender<Answered> }, // status, actions, commands
    Flush { reply: Sender<()> },
    Stop,
}

fn run(receiver: Receiver<ToWorker>, mut runtime: Runtime) {
    let mut sleep = None;
    loop {
        let next = match sleep {
            Some(until) => receiver.recv_timeout(until),
            None => receiver.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match next {
            Ok(ToWorker::Stop) | Err(RecvTimeoutError::Disconnected) => {
                runtime.flush();
                return;
            }
            Ok(message) => handle(&mut runtime, message),
            Err(RecvTimeoutError::Timeout) => {}
        }
        sleep = runtime.run_timers();
    }
}
```

`Shared` gains `plugins: Plugins`, a handle holding the senders and the `Wanted` set as an atomic
bitmask. There are two senders into the one loop. `Observed` travels on a bounded channel that may
drop (section 4.4). Everything else travels on an unbounded one, and the loop takes from that one
first.

Two rules keep this from deadlocking, and both are checkable in review:

- **The worker holds no lock while Lua runs.** `Host::world` takes the session lock, copies, and
  releases. `Host::submit` only pushes onto a queue.
- **No thread waits on the worker while holding the session or messages lock.** A request that
  needs an answer from Lua (`RunAction`, `RunCommand`, `Ask`) returns a new `Handled::Plugin`
  variant from `Session::handle`, the way `Handled::Read` already lets go of the lock part way,
  and waits on the reply channel after the lock is released, for at most 30 s. After 30 s the
  caller is answered "still running" with exit status 75. The handler is not cancelled: it runs to
  its own budget and its outcome is logged as `plugin.action` or `plugin.command`.

### 4.4 Where observations come from

`Session::emit` is where the daemon's model has accepted a change: it runs under the session lock
after the record is updated. We add one call there, after `tell_api`:

```rust
self.plugins.observe(&payload, &self.panes);
```

`observe` checks the `Wanted` bitmask first. With no listener for that kind it returns after one
atomic load, so a daemon with no plugins pays nothing per event. Otherwise it builds an owned
`Observation` (section 6.1) and pushes it with `try_send` on a bounded channel of 4096. Lua never
runs under the session lock and never on a pane's reader thread.

**One report, one batch.** `Session::report` emits a report's change of facts before it installs
the change of session the same report carries. A listener that saw the two apart would judge
session A's facts against session B. So nothing is sent from inside `report`: `observe` collects
what the report changed and sends it once the whole report is applied, in a fixed order:
`pane.agent`, `pane.session`, `pane.facts`, `pane.state`. Every pane observation carries the pane's
session id, its context generation and its record's revision as they were when the change was
accepted.

A session id does not identify a context: a clear can keep the id, and the daemon resets its
compaction state on a clear either way (`Session::report`). So the pane record gains `context`, a
number the daemon raises whenever the agent's context starts over: an agent arriving, a new
session, a clear, a compaction. A handler that acts on a change guards its intent with the event's
`context`, not with the snapshot's. The number is part of the pane's record: it is written to the
daemon's state file, travels in the handoff's `Pane` message, and never falls. A pane restored
after a restart continues from the stored number, raised once, since whatever agent comes back
starts a context the plugins have not judged.

**A full queue.** `try_send` fails when the worker is 4096 observations behind. `observe` then sets
an atomic `gap` flag, drops the observation and logs `plugin.observations.dropped`, because the
session lock must never wait on Lua. `effects::Reports` drops the same way, but its senders send
again; nothing sends an observation again. So the worker, on finding the flag set, clears it,
delivers the observations that were queued at that moment and no more, and then delivers one
`resync` observation to every plugin. Counting the queue once bounds the wait: producers that keep
filling it cannot put `resync` off. A plugin's `resync` listener judges every subject again from
the snapshot. For that to be enough, a plugin must keep nothing that only an event can tell it. The
`compaction` plugin stores the context generation its flags are for and compares it with the
pane's, so a lost `pane.session` costs nothing (section 11.6). Before `resync`
is delivered the runtime drops store entries, timers and records for panes that are neither open
nor reopenable, which is what a lost `pane.forgotten` would have done.

A `resync` repairs what a snapshot holds: each pane's state, facts and context generation
(`muster.panes()`), each group and its members (`muster.groups()`), and what members hold unread
(`muster.holding()`). It cannot give back a dropped `msg.posted`, whose body no snapshot keeps: a
plugin that acts on what a message says misses that message.

`intent.done`, `banner.answered` and a prompt's answer cannot be rebuilt from a snapshot. They do
not use that queue: they arrive as `ToWorker::Completed` on the unbounded channel, whose length is
bounded by what a plugin may have in flight (section 6.2).

`emit` is called per accepted change, not per output chunk. The finest-grained thing a plugin can
observe is a change to a pane's record or facts. No primitive hands Lua pane output, and none will.

Messaging has its own lock and its own publish path. Its changes are observed from
`Messages::appended` in `daemon/messages/mod.rs`, which every change to the messaging log passes:
a post, a read cursor moving, an entry replicated from another machine. The rule is the same:
build, `try_send`, return. A change to a member's wake state that does not append to the log is
observed where the doorbell sets it.

### 4.5 Where intents go

A handler's call only queues an intent. A second thread, `plugin-intents`, carries intents out, so
Lua never waits on a lock, on the typist or on another machine, and a slow intent delays no
listener and no timer.

| Intent | Carried out through | Lock |
|---|---|---|
| `Compact`, `Clear`, `Cancel`, `TypeWhenReady`, `CloseOrphan` | `Session::handle`, as a CLI request is. | The session lock, for the call. The typing itself happens later, on the doorbell thread. |
| `Post`, `TellMaker`, `TellPerson`, `WakeAgain` | `messages::delivering_caused`, split in two: storing the message and ringing, and telling the other machines that keep a copy. | The messages lock, for the first part only. Never the session lock: `compact_nudges.rs` records why a post stays off the report path. |
| Any intent whose subject another machine owns | `Carrier::carry`, on a thread per linked machine, `plugin-carry-<machine>`, started on first use. | None while it waits. |

`delivering_caused` today stores a message and then calls `peer::tell`, which waits for each
machine that keeps a copy to answer. On `plugin-intents` that wait would hold every queued intent,
a cancel among them, behind one machine. So the function is split. `plugin-intents` stores the
message and rings, which is local, and the intent is `done` then. The telling of each other machine
is queued to that machine's `plugin-carry-<machine>` thread, which keeps one machine's messages in
order. A copy that could not be told is caught up by the replication that already runs when a link
comes back. Storing and ringing stay as they are within the first part: the messages lock is
released before the ring, as `delivering_caused` does today.

A carried intent is an API request (section 17.2), and its answer says what ended at once: a
refusal, `done`, or that a step is still pending. A compaction there ends only when the agent takes
its line, which may be many minutes away, and the answers on one link come in order, so no answer
waits for that: each step that ends later is pushed back over the link as a peer frame,
`IntentEnded` (section 17.1). With a thread per machine, a machine that does not answer delays only
the intents meant for it. `Lost::NotSent` becomes `refused` with `unreachable`, since the intent
did not run. `Lost::Unknown` becomes `lost`, since it may have, and so does a submission still
waiting on a machine when the last link to it ends (section 6.2). The daemon that carries an
intent out for another machine skips the rate limits and the cap below, which the plugin's own
daemon applied, and never carries it on to a third.

Each request carries a `Cause` naming the plugin, so the events it causes are attributed in the API
and the run log. `Cause` in `daemon/api/hub.rs` gains `plugin: Option<PluginId>`.

Every guard is checked by the daemon that owns the subject, under its lock, against the state as it
is then. Section 6.2 lists them.

A plugin may have 256 intents waiting. `Host::submit` refuses the next with `queue_full`. The queue
and the table of operations in flight belong to the host, not to a Lua state, so a reload keeps
both. When the daemon stops, intents not yet started are dropped and logged as
`plugin.intent.dropped`, and nobody is told: the plugin learns from `daemon.started` at the next
start that it must judge again.

`Host::publish` has the same shape. It checks the caps, queues and returns. A record or an event
goes to the API hub's queue. A decoration changes the pane's record, so it goes to `plugin-intents`
like an intent, without a completion. An event one plugin emits reaches the others as an
observation queued behind the handler that is running, never as a nested call.

## 5. The plugin model

### 5.1 What a plugin is

A plugin is a directory:

```
compaction/
  plugin.toml      what it is, read without running any code
  init.lua         runs once at load; registers listeners, timers, actions, commands
  lib/*.lua        optional; reached with require("lib.name")
  tests/*.lua      optional; run by `muster plugin test`
```

```toml
# plugin.toml
name = "compaction"            # [a-z][a-z0-9_]{0,31}; the plugin's id everywhere
version = "1.0.0"
api = 1                        # the lowest plugin API version it runs on
summary = "Compacts an agent's context past a threshold, and nudges it to compact itself."

[settings]                     # the keys it reads from [plugins.compaction], with defaults
compact_at = { type = "percent", optional = true }
nudge_at = { type = "percent", optional = true }
```

`plugin.toml` is data, like a harness directory's `manifest.toml`: `muster plugin list`, the version
check and the settings check all read it without starting a VM. `[settings]` is what lets
`config.toml` keep refusing unknown keys inside `[plugins.<name>]` (section 13).

The user's `init.lua` beside `config.toml` is a plugin too, with the fixed id `user`, no
`plugin.toml`, API version "whatever this daemon has", and no declared settings.

### 5.2 Layering

Plugins come from four sources, and a later source's plugin replaces an earlier one of the same
name, whole:

1. `builtin`: `plugins/<name>/` inside the daemon's data directory (`Data::locate`).
2. `package`: `plugins/<name>/` in an installed package (`package-fetching-and-pinning`).
3. `local`: `~/.muster/plugins/<name>/` on the machine the app runs on.
4. `user`: `init.lua`. It cannot share a name with another plugin, so it replaces nothing.

Handlers run in this order too. `muster plugin list` says which source each plugin came from and
which one it shadows.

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
-- ~/.muster/init.lua: this model, idle 55 minutes, over 400k tokens: compact.
muster.every("1m", function()
  for _, pane in ipairs(muster.panes{ directory = "~/src/big-repo" }) do
    local f = pane.facts
    if pane.state == "idle" and f.model == "opus" and (f.context_tokens or 0) > 400000
       and muster.now_ms() - pane.since_ms > 55 * 60 * 1000 then
      pane:compact{ expect_session = pane.session, unless_pending = true }
    end
  end
end)
```

### 5.3 Lifecycle

**Load.** The runtime reads `plugin.toml`, refuses a plugin whose `api` is above the daemon's
(section 10.3), creates the state, restores the plugin's store, and runs `init.lua` under the load
budget. Registration (`muster.on`, `muster.action`, `muster.command`, `muster.every`) is allowed
during load and refused afterwards with an error, except `muster.after` and `muster.schedule`,
which handlers call. A plugin whose `init.lua` raises is not loaded, and its previous version, if
one was running, is gone too: we do not keep old code running under a new file.

**Reload.** A changed file, a changed setting, or `muster plugin reload` unloads the plugin and
loads it again. The store survives. In-memory timers, decorations and non-persisted records do not;
`init.lua` declares them again. Durable timers survive.

**Disable.** `[plugins.<name>] enabled = false` at the root, `muster plugin disable <name>` until
the daemon restarts, or the circuit breaker.

**`--no-scripts`.** `muster-daemon --no-scripts`, or `MUSTER_NO_SCRIPTS=1` in the daemon's
environment, loads `builtin` plugins only. It is for a broken `init.lua`: the shipped behavior
keeps working while the user's code is out of the way. A running daemon gets the same effect from
`muster plugin disable --all-user`.

## 6. Observations and intents

### 6.1 Observations

An observation is an owned value with a kind, a subject, and whether this daemon owns the subject.

```rust
pub struct Observation {
    pub kind: Kind,
    pub subject: Subject,     // Pane(id), Group(id), Machine(id), Plugin(id), None
    pub owned: bool,          // false for a pane or group mirrored from a linked daemon
    pub session: Option<String>, // for a pane: its session when the change was accepted
    pub context: u64,         // for a pane: its context generation then (section 4.4)
    pub rev: u64,             // for a pane: its record's revision then
    pub at_ms: u64,
    pub body: Value,          // the event's own fields, as below
}
```

| Kind | Subject | Fields | Sent when |
|---|---|---|---|
| `pane.opened` | pane | `pane` | A pane is made, restored, or first seen on a linked machine. |
| `pane.closed` | pane | `pane`, `reason`, `by` | `Session::forget`. The pane's store entries are kept until `pane.forgotten`. |
| `pane.forgotten` | pane | `pane` | A closed pane can no longer be reopened (`reopen_closed_minutes` ran out). Store entries, timers and records for it are dropped after delivery. |
| `pane.state` | pane | `from`, `to`, `source`, `from_source`, `activity`, `since_ms` | The pane's state or its source changed. `source` is `hook`, `screen`, `process`, `osc7501` or `link`. |
| `pane.facts` | pane | `changed` (the keys), `facts` | A report changed the pane's facts: `context_used`, `context_tokens`, `subagents`, `waiting`, `compacting`, `model`. `changed` lists the keys that differ from before. A report that repeats the last one sends nothing. |
| `pane.agent` | pane | `from`, `to` | An agent arrived in the pane or left it. |
| `pane.session` | pane | `from`, `to`, `change` | The session id changed, or the context was `cleared` or `compacted`. |
| `pane.turn` | pane | `serial`, `typed_by` | A turn began, or the daemon corrected who typed it: the same `serial` with a new `typed_by`. `typed_by` is `someone`, `doorbell` or `chore`. |
| `pane.unread` | pane | `program`, `bytes` or nil | A program stopped reading its input, or started again. |
| `pane.wait` | pane | `reason`, `since_ms`, `ran_out` | A declared wait began, ended or ran out. |
| `pane.moved` | pane | `directory` | The working directory changed. |
| `pane.rest` | pane | `since_ms` or nil | The pane came to rest or left it (`rest_since_ms`, section 11.2). |
| `pane.orphaned` | pane | `maker`, `orphan` | A helper's maker closed, or somebody kept or adopted the helper since. `orphan` is the pane's field of that name (section 11.2), nil once it is no longer one. |
| `pane.lifecycle` | pane | `revision` when present | A local helper's turn, wait, activity, maker availability, messaging facts or eligibility to close changed. Read the pane again. A missing revision means the daemon no longer tracks it as a helper or an orphan. |
| `msg.posted` | group | `group`, `seq`, `from`, `to`, `urgent`, `body` (first 4 KiB) | A message was stored. `urgent` is true when it was delivered at once, at work too. |
| `msg.read` | group | `group`, `by`, `through` | A member's read cursor moved. |
| `msg.holding` | group | `group`, `member`, `holding` or nil | What a member holds unread changed: it began or stopped holding, a partial read moved its first unread message, or its wake state or reach changed. `holding` is the entry `muster.holding` returns (section 11.2). |
| `busy.changed` | none | `participant`, `busy` | An answer about a participant's busyness arrived or expired. |
| `person.reach` | none | `in_reach` | The person became reachable or unreachable. |
| `link.changed` | machine | `machine`, `up` | A link to another machine came up or went down. |
| `intent.done` | pane or none | `op`, `id`, `intent`, `step`, `outcome`, `reason`; `session` and `context` are the pane's when the intent was submitted | An intent this plugin submitted finished (section 6.2). Delivered to that plugin only. |
| `timer` | pane or none | `key`, `data`, `late_ms`, `attempt` | A durable timer is due (section 8.3). Delivered to its plugin only. |
| `resync` | none | `dropped` | Read the current snapshot after missed observations or when enabled. The latter has `dropped = 0`. |
| `banner.answered` | none | `key`, `picked`, `text` | The person answered a banner this plugin raised. Delivered to that plugin only. |
| `config.changed` | none | | The plugin's resolved settings changed. A reload follows unless the plugin registered for this. |
| `daemon.started` | none | `how` | Once, after load: `fresh`, `restored` (after a restart) or `handoff`. |
| `plugin.<id>.<namespace>.<name>` | none | the payload | Another plugin called `muster.emit`. |

**The status source.** `osc-7501-and-7577-adoption` requires every status event to say where the
state came from. Today the pane record has one boolean, `state_reported`. We add
`StateSource state_source` to `Pane` in `proto/muster_daemon.proto` and in `proto/muster_api.proto`.

The state a pane shows is composed from several facts, and its source is the source of the fact
that decided it:

| State shown | Decided by | Source |
|---|---|---|
| `working`, `blocked`, `idle` | The agent's activity. The agent's own report wins over the manifest's screen rules, which win over an OSC 7501 sequence. An OSC sequence counts only in a pane holding a recognized agent whose manifest opts in. | `hook`, `screen` or `osc7501` |
| `waiting` | A wait the agent declared in its facts, or one read off its screen. | `hook` or `screen` |
| `stuck` | The daemon measured that the program stopped reading its input (`Reported::UnreadInput`). | `process` |
| `done` | `finished_unseen`. | The source of the state it covers, or `process` once the agent has exited. |
| `unreachable` | The link to the pane's machine is down. | `link` |
| `unknown`, no agent, or the program exited | The pane's process. | `process` |

A pane shown through a link that is down is `unreachable`, which the mirror sets
(`lost` in `daemon/api/linked.rs`). Its source is a fifth value, `link`, which only a mirrored pane
has. The ruling names four sources, all of them ways a daemon learns its own pane's state; `link`
is ours, added so that this state has a source too.

State and source are not stored: they are derived, together, where the pane's record is published.
The pane keeps the inputs apart: the detector's state with the detector's source, the declared wait
with where it was read, the unread input, and `finished_unseen`. One function, beside
`Pane::shown_state`, turns them into the state shown and its source. Every writer changes an
input and none sets a source, so `Session::report` starting a wait, a person seeing a finish, an
agent exiting under a `done`, and a link going down all publish a source that matches. `done` over
an agent that has exited takes `process`.

Nothing emits `osc7501` until that ruling is built; the enum reserves it so that plugins written
now handle it. `state_reported` keeps the meaning it has: the detector's state came from the
agent's own report. It is not derived from the shown source, so a hook-reported agent that becomes
`stuck` still has it set.

`pane.state` is sent when either the state or the source changes. A pane that stays `idle` while
its source goes from `hook` to `screen`, because its hooks stopped reporting, tells its listeners.
A plugin that acts on a state should check the source when being wrong is costly: `screen` and
`osc7501` are read from bytes a program printed, and `hook` is not.

A pane also has `activity`: the `muster_msg::Activity` the Rust watches judge by today (`working`,
`blocked`, `idle`, `waiting`, `stuck`, and never `done`). The three ports read `activity`, so a
finish nobody has looked at changes nothing they decide.

### 6.2 Intents

An intent is a request to change something. A handler's call returns at once and never blocks. The
daemon carries the intent out after the handler returns (section 4.5), checks its guards, and sends
the plugin an `intent.done` with one of these outcomes:

| Outcome | Meaning |
|---|---|
| `done` | It happened, as the table below says for each intent. |
| `refused` | A guard failed and nothing happened. `reason` names it: `no_pane`, `no_agent`, `session_changed`, `context_changed`, `block_changed`, `pending`, `cannot`, `not_orphan`, `not_at_rest`, `quiet`, `already_told`, `first_changed`, `unreachable`, `rate_limited`, `queue_full`, `disabled`. |
| `gave_up` | Typing was tried and the agent never took the line (`Compaction::given_up`), or `give_up_after` ran out first. |
| `cancelled` | The plugin cancelled it before it was typed. |
| `superseded` | A later request for the same pane replaced it before it ran. |
| `lost` | It was sent to the machine that owns the subject, and no answer came or the link ended while a step was pending. It may have run. |

```rust
pub enum Intent {
    Compact { pane: PaneId, focus: Option<String>, then: Option<String>, guards: Guards },
    Clear { pane: PaneId, then: Option<String>, guards: Guards },
    TypeWhenReady { pane: PaneId, text: String, typed_as: TypedAs, guards: Guards,
                    give_up_after: Duration },
    /// Takes back this plugin's own queued Compact, Clear or TypeWhenReady, if not yet typed.
    Cancel { pane: PaneId, op: String },
    Post { to: Vec<Recipient>, group: Option<GroupId>, body: String,
           delivery: Option<Delivery>, alone: bool, options: Vec<String>, guards: Guards },
    TellMaker { helper: PaneId, body: String },
    TellPerson { body: String, about: Option<PaneId>, options: Vec<String>, key: Option<String>,
                 block: Option<u64> },  // the `block_since_ms` this notice is about
    WakeAgain { member: String, group: GroupId, expect_first: u64 },
    CloseOrphan { pane: PaneId },
}

pub struct Guards {
    pub expect_session: Expect,   // Any, NoSession, or Is(id)
    /// Refuse unless the pane's context generation is still this one (`context_changed`).
    pub expect_context: Option<u64>,
    /// Refuse if the pane already has a compaction, a clear or a follow-up queued.
    pub unless_pending: bool,
}

pub enum TypedAs { Ring, Chore }  // who the turn is attributed to: `TypedBy::Doorbell` or `Chore`
```

| Intent | Rust carries it out with | Guards always applied |
|---|---|---|
| `Compact`, `Clear` | `Session::compact` and `Session::clear`, extended with `Guards` and the operation's key. The typist does the typing. | The pane exists, an agent is in it, its harness can compact or clear (`cannot` otherwise). |
| `TypeWhenReady` | A new `Line` implementation for the typist, typed as `Input::Ring` or `Input::Chore`. Always with its Return. | The pane exists, an agent is in it, and its manifest can read its prompt (`cannot` otherwise). It does not need a harness that compacts. One line per pane at a time: it waits behind a compaction or a rename. `give_up_after` runs from when the daemon accepts the intent, defaults to 10 minutes, and bounds the wait for a ready prompt; once the line is typed, the typist's own limit on Return presses applies. |
| `Cancel` | `Compaction::threshold_is`, generalized: it removes queued work by the key of the operation that queued it. | The work is this plugin's own. A person's ask is never removed, which is the rule `threshold_is` keeps today. Cancelling nothing is `done`. |
| `Post` | `Service::post_as_muster`, `tell_as_muster` or `tell_alone_as_muster`, or `notices::post_at_home` when the group's home is another machine. `to` may name several members of `group`. | Each recipient exists. The message is attributed to `@muster` and stores the plugin's id (`via_plugin`). `guards` apply when the one recipient is a pane: they are checked when the post is carried out, so a nudge is not posted to a pane that began compacting after the handler ran. |
| `TellMaker` | `makers::tell_maker`, unchanged. It finds the helper's current maker, posts in the pair's group about both, and follows a renamed participant on another machine. | The pane is a helper whose maker is known (`no_pane` otherwise). |
| `TellPerson` | `notices::tell_the_person`, on the daemon that owns `about`. | `about` is not quiet, unless it is a helper: a helper is quiet by construction, and telling the person about one is the escalation `makers::judge` allows today. With `block`, that daemon refuses with `block_changed` if the pane is no longer in the block that began then, and with `already_told` if the person was already told about it. |
| `WakeAgain` | `Service::wake_again`, then the ring, on the member's daemon. | The member still holds `expect_first` as its first unread message (`first_changed` otherwise) and its doorbell can ring. |
| `CloseOrphan` | `Session::close_with_maker`, unchanged. | Everything that function rechecks under the lock: the maker is still closed and nobody kept or adopted the helper (`not_orphan`), no unread input, no declared wait, no restart under way, and an idle agent or, with no agent detected, the grace `agent_to_come` (`not_at_rest`). |

What `done` means differs by intent:

| Intent | `done` means |
|---|---|
| `Compact`, `Clear`, `TypeWhenReady` | The agent took the line (`step = "line"`), and then the follow-up (`step = "then"`). |
| `Cancel` | None of this operation's queued work remains. |
| `CloseOrphan` | The pane closed. |
| `Post`, `TellMaker`, `TellPerson` | The message was stored in its group, here or at the group's home, and rung here. |
| `WakeAgain` | The wake was queued to ring. |

A post's guards are checked under the session lock just before the post is stored or sent to its
group's home. A context that changes after that check and before the post lands is not caught:
storing the post under the session lock would break the lock order `compact_nudges.rs` records.
A retry of a post that ended `lost` is not checked again, since the home may hold it already.
`intent.done` names the post's pane when it was to one pane.

There is no general "close a pane" intent in v1. The only close a port needs is the orphan's, and
its safety is in the rechecks `close_with_maker` already makes.

`Compact` with `expect_session` and `unless_pending` is the conditional form of `pane.compact` that
section 1.1 says is missing. The same fields and the operation's key are added to `CompactAgent`
and `ClearAgent` in the MIP-10 API and to `muster pane compact`, since a person's script has the
same race a plugin has.

**Operations.** An operation is named by (plugin, pane or none, `op`). `op` is a string the plugin
chooses, and the runtime makes a unique one when it gives none. `op = "threshold"` on two panes is
therefore two operations.

- Submitting an operation that is still in flight returns it and submits nothing, so a handler that
  runs twice asks once.
- The table of operations in flight belongs to the host, so it survives a reload and its
  completions reach the reloaded plugin. A handler ignores an `intent.done` whose `op` it does not
  know. The table does not survive a daemon restart or a handoff. There the plugin receives
  `daemon.started` and judges again.
- `op` is a name, not an identity: a pane crosses its threshold many times under the one name
  `"threshold"`. Each submission also gets an `id`, which the call returns and `ev.id` carries in
  `intent.done`; a call under an `op` still in flight returns the `id` already in flight. The
  plugin's own daemon makes it: ids start from that daemon's clock when it starts, in milliseconds
  times 1000, and only rise, so neither a restart nor a successor reuses one. A new call under the
  same `op` is a new submission and always runs.
- `muster.retry(ev)` sends a `lost` submission again under its `id`, and the daemon that may have
  carried it out answers from what it remembers, or carries it out if it never saw it: the plugin
  learns what happened, or the intent runs once. That daemon keeps an intent another machine
  carried to it for 10 minutes after it ends, by that machine and the `id`. A post kept at a
  group's home on another machine follows the operation ids of programs' posts (MIP-10, section 5):
  the plugin is the client, the `id` under the asking machine's name is the operation, and the home
  keeps it with the post for a day, reading it back from the group's log after a restart; the
  memory of an intent does not survive that daemon's restart. A retry while no link to that
  machine is up is declined with `unreachable`, so a handler that retries on `lost` cannot spin,
  and one that cannot reach the machine once taken ends `lost` again; a retry of an `id` this daemon no longer knows, 10 minutes after it ended, is
  declined with `unknown_submission`. After either the outcome cannot be learned, and the plugin
  judges again from the state as it is. A retry of a submission that did not end `lost` sends its
  outcome again, and one still in flight sends nothing.
- The typist keeps the operation's key with the line it is to type. `Compaction::taken` and
  `given_up` match on the line's text today, which cannot tell a request from the identical one
  that replaced it. They take the key.
- An intent with `then` completes twice: `step = "line"` when the agent took the compact or clear
  line, and `step = "then"` when it took the follow-up or the typist gave up on it. Every other
  intent completes once, with `step = "line"`.
- A typing intent's guards are checked at three points, and not the same ones at each. When the
  daemon accepts it: all of them. Immediately before the typist types the line: that an agent is
  there, `expect_session` and `expect_context`, so an agent that left or a context that changed
  while the line waited ends it `refused`. Not `unless_pending`, which would refuse the intent for
  its own queued line. Before the follow-up: only that an agent is there. A clear or a compaction
  begins a new context by design, and the follow-up belongs to the context its own line began,
  which is what `Compaction::session_began` keeps today.

**Rate limits.** Each plugin may submit 20 intents a second with a burst of 40, and 4 a minute to
any one pane of the kinds that type (`Compact`, `Clear`, `TypeWhenReady`). Past either, the intent
is `refused` with `rate_limited`. These are compiled in.

## 7. Sandbox, budgets and the circuit breaker

### 7.1 What a plugin can reach

Each state is created with only these standard libraries: `base`, `string`, `table`, `math`,
`utf8`, `coroutine`. From `base` we remove `dofile`, `loadfile`, `load` and `collectgarbage`.
`print` writes to the run log as `plugin.print`. There is no `io`, no `debug`, no `package`, and no
`os` except `os.time`, `os.date`, `os.clock` and `os.difftime`, which read the `Clock` so that a
test's fake clock governs them.

`require` is ours. It resolves a dotted name to a `.lua` file inside the plugin's own directory and
refuses anything else, including `..`, an absolute path and a symlink that leaves the directory.
`require("muster.test")` resolves to the test library, and only under `muster plugin test`.

A plugin cannot read a file, open a socket, start a process or read the environment. It reaches
the outside world only through intents, and each intent is one of nine typed requests the daemon
checks. A plugin that needs to run a program types a command into a pane, where the person can
see it.

Lua bytecode is never loaded: `mlua` is set to accept text chunks only.

### 7.2 Budgets

| Limit | Default | When it is reached |
|---|---|---|
| Memory per plugin | 16 MiB | The allocation fails, the handler raises, and the plugin is stopped: a state that ran out of memory mid-update cannot be trusted. |
| Instructions per handler | 10 million | The handler is interrupted with an error. The state is intact and the plugin keeps running. |
| Instructions for `init.lua` | 50 million | The load fails. |
| Wall time per handler | 250 ms | Measured, not enforced. The same hook reads the clock, and a handler found past the limit is interrupted like one past the instruction limit. A handler that returns late is counted as a failure after the fact. |
| Registrations per plugin | 256 listeners, 1024 in-memory timers, 64 actions, 32 commands | The call that would pass the limit raises. |

The wall-time limit cannot be a hard deadline, because the hook runs only between Lua instructions
and cannot interrupt native code. Two rules keep the worst case small. Every host function is
non-blocking by contract: it reads the snapshot or pushes onto a queue, and takes no lock another
thread holds for long (section 4.5). And the only native code a plugin can keep busy is the
standard library's own, such as `string.rep` or a pattern match over a long string, whose input the
memory cap bounds.

The budget covers every way a handler can run code. A coroutine has its own hook in Lua, so the
runtime wraps `coroutine.create` and `coroutine.wrap` to install the hook on each new coroutine,
and all of a handler's coroutines draw on one count. `pcall` cannot swallow a budget error: once a
handler is past its budget the hook raises again at every later check, and the runtime counts the
handler as failed whatever it returns.

A handler that fails does not undo what it did. Intents it submitted stay submitted and its store
writes stay written. Lua has no transaction to roll back, and a plugin whose handler must be all or
nothing submits its intent last.

When a plugin stops, for memory, a failed reload or `disable`, the host drops everything it held
for it: listeners, timers, decorations, records that are not persisted, and an open prompt.
Operations in flight finish, and their completions are discarded.

The instruction count comes from a Lua debug hook that fires every 10,000 instructions. `[lua]` in
`config.toml` sets `memory_mib` and `handler_instructions` for every plugin. They are not settable
per plugin: a plugin that needs more than the default is one we want to hear about.

### 7.3 The circuit breaker

The breaker counts failures per handler: one listener, one timer, one action or one command. A
failure is a Lua error or a budget reached. A refused intent is not a failure.

A handler is disabled after 5 failures in a row, or 10 within 10 minutes. The plugin keeps running
without it, is reported as `degraded`, and the person is told once per plugin per load, through the
banner:

> **Plugin `stalls`: a listener stopped.** `on("msg.holding")` at `init.lua:41` failed 5 times in a
> row. Last error: `attempt to index a nil value (field 'pane')`. Stall notices from this machine
> are off until the plugin is reloaded.
>
> [Reload] [Disable plugin]

The last sentence is the plugin's `impact` line from `plugin.toml` (`impact = "Stall notices from
this machine are off"`), so the banner says what the person lost. A plugin stopped for memory, or
one that failed to load, raises the same banner with its own first line.

A reload clears the breaker. Nothing re-enables a handler on a timer: a handler that fails five
times on the same input fails a sixth time.

### 7.4 With every plugin broken

A pane's state, its header and its row are computed in Rust from detection and reports, and no
plugin sits between them and the screen. With every plugin failed, disabled or absent, panes show
their agent state exactly as before. What is lost is what the plugins did: no threshold
compaction, no helper or stall notices, no decorations. `muster pane compact`, messaging and the
doorbell are Rust and keep working. `muster window` adds one line while any plugin is failed or
degraded, naming it.

## 8. State and timers

### 8.1 `PluginStore`

Each plugin has one store with two scopes: its own, and one per pane.

```lua
muster.store:get(key)            -- any JSON value, or nil
muster.store:set(key, value)     -- value: nil, boolean, number, string, array, or string-keyed table
muster.store:delete(key)
muster.store:keys()

local s = pane:store()           -- the same four methods, scoped to this pane
```

A write changes memory at once and marks the store dirty. The worker saves a dirty store one
second after the first write since the last save, the way `Persister` delays the state file, and
`Runtime::flush` saves immediately. A read always sees the last write. A crash can lose up to that
second of `set` calls, and a plugin for which that matters uses a durable timer, which is saved
sooner (section 8.3).

The file is `~/.muster/daemon/<install>.plugins/state/<plugin>.json`, written with
`persist::replace` (temporary file, `sync_data`, rename):

```json
{
  "version": 1,
  "plugin": "compaction",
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
| Size | 256 KiB per plugin, measured on the file as it would be written, so keys, durable timers and persisted records all count, and checked at every call that adds to it. 4 MiB for all plugins on one daemon. The call that would pass either returns `nil, "store_full"`. A key is at most 128 bytes. |
| A pane closes | Its entry moves from `panes` to `closed_panes`, so a pane reopened within the hour gets its state back. `pane.forgotten` deletes it. |
| A plugin is removed | Its file stays. `muster plugin forget <name>` deletes it. A plugin that comes back finds its state. |
| A file does not parse | It is renamed `<plugin>.json.corrupt-<seconds>`, as `persist::move_aside` does, the plugin starts empty, and `plugin.store.corrupt` is logged at warn. |
| A newer `version` | The plugin is not loaded, and the file is left alone. An older daemon must not rewrite a newer daemon's state. |
| A save fails | Logged as `plugin.store.write_failed` and retried at the next write. The plugin keeps running on memory. |

The format follows the state file's rule in `daemon/persist.rs`: a new field needs a default, a
field is never renamed, and anything else raises `version`.

### 8.2 Across a handoff

The handoff in `daemon/handoff/mod.rs` already has the two points this needs: the old daemon
settles its pane readers and captures state before it sends, and the successor adopts the panes,
sends `Ready`, and serves only after `Commit`. Plugins join it like this:

1. **Quiesce.** After the readers settle, the old daemon freezes `plugin-intents`: it waits up to
   5 s for the intent it is carrying out to return, and takes nothing more from its queue.
   Submissions are still accepted, with an id, and wait. Requests a `plugin-carry` thread has
   already sent are abandoned: a late answer is discarded. Then it sends the worker `Quiesce`.
   The worker finishes the handler it is in, delivers every completion that has already arrived,
   so that a plugin's store records what is known to have run, and stops: no listener and no
   timer runs until `Resume`. What arrives after that is kept. The worker answers with every
   plugin's state serialized from memory, which is the truth even when a save has failed, and
   then tries to save. If no answer comes in 5 s the handoff fails as it does when a pane cannot be
   captured, and the old daemon carries on.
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
5. **Refused or failed.** The old daemon sends the worker `Resume` and thaws `plugin-intents`,
   which carries out the intents that waited, in order. The worker carries on with the queue it
   kept, timers that came due fire, and each plugin receives `resync` and judges again. On success
   the old daemon drops the intents that waited, logging each as `plugin.intent.dropped` with
   `why = handoff`.

**What a handoff does to work in flight.** Three kinds are lost, and the successor knows of none of
them: intents queued and not started, lines queued with the typist and not yet typed (a queued
compaction does not cross a handoff today either), and carried requests whose answer had not come.
The first two did not run. The third may have. The memory of submissions (section 6.2) does not
cross either, so after a takeover, as after a restart, `muster.retry` of an earlier id is declined
with `unknown_submission` and the plugin submits again; the successor's ids start above the old
daemon's, so none is reused.

So across a handoff or a restart an intent is delivered at least once if the plugin asks again, and
nothing stops a second run except the intent's own guards. A plugin therefore records an intent as
done when `intent.done` says so, not when it submits, and asks again from `daemon.started` for
whatever its store does not show as done. That is safe where a guard makes a repeat harmless: a
compaction that ran raised the pane's context generation, so the repeat is refused with
`context_changed`; a wake-again names the message it is for; a notice to the person names its
block. A post has no such guard. A nudge or a notice to a maker that was stored, and whose
completion was then lost, is posted a second time, and each port says in its commit whether it
accepts that or records more. Typing with no guard, which is what the `wake` plugin does, can also
happen twice, and section 11.7 says so.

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

This replaces the four values the features carry by hand today: `Compaction.nudged`, `maker_told`,
`stalls_told` and `block`. Each port removes its own, except `block`, which stays on the pane for
`TellPerson`'s `block` guard (section 9).

An orderly stop is the same as step 1 without the answer: `Stop` saves every dirty store before the
worker returns.

### 8.3 Timers

```lua
muster.after("10s", fn)          -- once; returns a handle with :cancel()
muster.every("1m", fn)           -- repeating; registered in init.lua only
muster.schedule{ key = "wake:1", after = "20m", pane = pane.id, data = { prompt = "..." } }
muster.schedule{ key = "wake:2", at_ms = 1796400000000 }
muster.unschedule("wake:1")
muster.scheduled()               -- the plugin's durable timers
```

A duration is a string with a unit: `"500ms"`, `"10s"`, `"2m"`, `"1h"`. A bare number is an error,
because nobody can tell from `muster.after(30, fn)` whether it means seconds.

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
muster.on("pane.state", fn)                      -- scope = "local"
muster.on("pane.state", { scope = "all" }, fn)
```

- **`local`**, the default: the listener hears an observation only when `owned` is true. A pane is
  owned by the daemon that holds its PTY. A group is owned by its home daemon (`home_of`).
  Observations with no subject (`person.reach`, `busy.changed`) are local to each daemon.
- **`all`**: it also hears observations about mirrored panes and groups, with `ev.owned == false`.
  Two linked daemons running an `all` listener both hear every event, so a plugin that asks for
  `all` must itself make sure only one copy acts.

Timers, actions and commands run on the daemon they were registered or invoked on, and have no
scope.

Reading is not scoped. `muster.panes()` returns mirrored panes too, each with `owned` and
`machine`, so a `local` listener on a group can read its members wherever they run. A mirrored
pane whose link is down has `state == "unreachable"`.

An intent on a pane this daemon does not own is carried to the owner over the link by `Carrier`,
with the plugin named in its `Cause`, and the owner applies every guard. If the link is down the
intent is `refused` with `unreachable`. If it was sent and no answer came, it is `lost`
(section 4.5).

**One owner per subject.** A built-in plugin checks ownership before acting. For example,
`stalls` observes every holding so the long-dialog watch knows when a local pane has an unread
message in a group kept elsewhere.

| Plugin | Subject | Which daemon acts |
|---|---|---|
| `compaction` | A pane | The pane's own daemon. It needs nothing from elsewhere, so it keeps working with the laptop asleep. |
| `stalls` | A group | The group's home daemon. It reads members on other machines from the mirror, and a member whose machine is unreachable is itself something to tell whoever waits. |
| `helpers` | A helper pane | The helper's daemon, which is where `makers::look` runs today. It posts to a maker elsewhere through the message router, and asks whether that maker is busy through `Busy`. |
| `wake` | A pane | The pane's own daemon. `muster wake --pane` naming a pane elsewhere is forwarded to it (section 14.1), so the timer lives where the pane does. |

Only the group's home judges a group stall. A daemon that cannot reach that home resumes
following its group watches when the link returns.

**What a group's home knows about a member elsewhere.** A stall is judged from facts only the
member's own daemon has: whether a wake for it is pending, rung, left unsent or held and why,
whether its prompt is covered, whether its maker will hear of a block, and whether its pane closed
and who closed it (`stalls::members`). The mirror carries pane records, group records and the
message log, and none of these. So the member's daemon works them out, in Rust as it does today,
for each (member, group), and sends them to the group's home over the link as `MemberHolding`
(section 17.1) on every change. The home's `muster.holding()` returns them beside its own
members'.

When a link comes up, the member's daemon sends a whole replacement: every entry it has, each
marked with an `epoch` it raises per link, then `MemberHoldingsEnd` with that epoch and the count.
The home publishes the replacement only when the end marker matches its epoch and count. The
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
refused, and `muster window` already says which machine's daemon is older.

`WakeAgain` for a member elsewhere is carried to the member's daemon with `expect_first`, the
sequence number of the message the home believes the member holds first. That daemon refuses with
`first_changed` if the member has read past it, and its memory of operations (section 6.2) makes a
repeated request ring once.

**Long blocks.** A long block is about one pane, not a group, so that part of the `stalls` plugin
listens on the pane's own daemon. It and a group stall's escalation both tell the person with
`TellPerson{ about, block = pane.block_since_ms }`, which is carried out on the pane's daemon.
`block_since_ms` names one block. That daemon refuses with `block_changed` if the pane is no
longer in that block, so a notice decided during one dialog never claims a later one. It holds one
flag per block, the `block` value that crosses a handoff today, and refuses a second notice for
the same block with `already_told`. Two daemons can then judge one block without telling the
person twice.

## 10. Code distribution and reload

### 10.1 Built-in plugins

`assemble_daemon_data` in `./dev` copies the repo's `plugins/` directory into the data directory
as `muster-daemon-data/plugins/`. It travels with the daemon everywhere the daemon goes: in the
bundle, in the archive sent to an SSH machine, beside a SwiftPM build. `Data::locate` already finds
the directory. `plugins/` is not added to `REQUIRED`: a daemon whose data has no plugins starts and
says so in `muster plugin status`.

A built-in plugin and the daemon are the same build, so no version check applies between them.

### 10.2 Pushed plugins

The app reads `init.lua`, `~/.muster/plugins/` and installed packages on the machine it runs on,
and pushes them to every daemon it is attached to, in the same pass that sends settings
(`send_settings` in `muster-daemon-client/src/follow.rs`). A daemon reads no config file, and it
reads no plugin file outside its own directories either.

The request is `SetPlugins` (section 17.1). It is a whole replacement: the sources, every file's
bytes, and the resolved `[plugins]` settings. The daemon:

1. Checks the whole push before it writes anything, and refuses it whole on the first failure:
   the caps (1 MiB a file, 8 MiB in all, 64 plugins, 256 files a plugin); every plugin name against
   the pattern of section 5.1; every path relative, with no `..`, no empty part and no leading `/`;
   no two paths in a plugin equal, or equal when case is ignored; every file's bytes matching its
   declared SHA-256.
2. Writes it as a generation: `~/.muster/daemon/<install>.plugins/code/<generation>/`, where the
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
5. Answers with a `LoadReport` per plugin, which `muster reload` prints, and removes every
   generation but the current one and the one before it.

One mutex in the `plugins` module covers steps 1 to 5, so two pushes never interleave and the
generation a daemon runs is the one `current` names. A daemon that stopped part way restarts from
`current`: before step 3 that is the old generation. Staging directories and generations nothing
names are removed at start.

A daemon that starts with no window attached, after a reboot or on an SSH machine, loads the
built-in plugins and then the generation `code/current` names, with the settings in its manifest.
That is how a remote daemon keeps compacting with the laptop closed.

When two apps are attached to one daemon, the last push wins. `manifest.json` records which, and
`muster plugin status` says so. We do not merge two users' plugins.

The app pushes on config load, on `muster reload`, and when a watched plugin file changes. The
Swift `ConfigWatcher` gains `init.lua` and `~/.muster/plugins/`.

### 10.3 Version checks

Three versions are involved, and each answers a different question:

| Version | Today | Answers |
|---|---|---|
| Daemon protocol (`PROTOCOL`) | 1.20 | Can this app send `SetPlugins` to that daemon? It needs the minor `version::PLUGINS` names. |
| Plugin API (`PLUGIN_API`, new) | none; starts at 1 | Can this daemon run that plugin? |
| MIP-10 API (`API`) | 0.8 | Can that client read plugin records? It needs the plugins minor of the API. |

This document writes those two minors as 1.21 and 0.9. The numbers are settled when the change
lands, not here: `version_rule` in each crate's `tests/compatible.rs` allows one minor past the
last published schema, the published schemas are 1.19 and 0.7, and 1.20 and 0.8 in this tree have
not shipped. The rule for the daemon protocol is that plugin messages take a minor no shipped
build has: its `Welcome` carries a version and no feature list, so a minor is all a client can
check. If 1.20 ships before the first plugin message lands, plugins start at 1.21; if not, they
join 1.20, and every later plugin stage that adds a message after a release raises the minor
again. Two development builds that share an unshipped minor are not supported against each other.
The API is different: `Features` lists what a daemon serves, and each new capability is listed by
name (section 17.2).

**A daemon too old for plugins.** The client checks the daemon's protocol minor with `too_old`
before sending, as it does for every newer request, and reports "this machine's daemon is older
than plugins" in `muster reload` and `muster window`. In practice an app upgrades an older
daemon by handoff before it sends settings, so this is seen only where the handoff was refused.

**A plugin too new for a daemon.** The plugin API version is an integer, `muster.api_version` in
Lua. It rises by one whenever the API gains something, and nothing is removed without a new major
line of Muster. A plugin declares the lowest it runs on, `api = N`. A daemon whose `PLUGIN_API` is
lower does not load that plugin, reports `needs plugin API N, this daemon has M`, and raises the
plugin banner. Other plugins load. We refuse the whole plugin, not the missing function, because a
plugin that half works is harder to notice than one that says it is off.

The plugin API version is separate from the daemon protocol because they change for different
reasons: adding a Lua function changes no wire message, and most protocol changes add no Lua
function. It is the number a package pins against.

## 11. The Lua API

Everything is under the global `muster`, plus the `ui` table. This is plugin API version 1. The
reference documentation is generated from the Rust table that registers these (section 16), so the
table below is the design and that output is the contract.

### 11.1 Registration, in `init.lua`

| Call | |
|---|---|
| `muster.on(kind, [opts,] fn(ev))` | A listener. `opts`: `scope` (`"local"` or `"all"`), `pane`, `harness`, `group` to filter by subject, `name` for logs. `kind` may end in `.*`. |
| `muster.every(duration, fn())` | A repeating timer. |
| `muster.action(name, spec, fn(ctx))` | A named action (section 14.1). |
| `muster.command(name, spec)` | A CLI subcommand (section 14.2). |
| `muster.group_defaults{ default, named }` | Policies for groups created on this daemon (section 11.8). |

### 11.2 Reading

Every read inside one handler sees one snapshot, taken before the handler started. The snapshot
can be newer than the event being handled: by the time a `pane.facts` listener runs, the pane may
be in another session. What the event says changed is in `ev`, with `ev.session`, `ev.context` and
`ev.rev` (section 4.4). A handler decides from `ev` and uses the snapshot for everything else.

| Call | Returns |
|---|---|
| `muster.panes([filter])` | Panes. `filter`: `owned`, `harness`, `state`, `directory` (a path prefix), `maker`, `helper`. |
| `muster.pane(ref)` | One pane by id or callsign, or nil. |
| `muster.groups()`, `muster.group(id)` | Groups: `id`, `name`, `home`, `owned`, `members` (each `name`, `pane`, `kind`). |
| `muster.holding([group])` | What members hold unread, one entry per (member, group): `member`, `pane`, `group`, `first` (a sequence number), `first_at_ms`, `authors`, `woken`, `wake` (`"none"`, `"pending"`, `"rung"`, `"unsent"` or `"held"`), `held_reason`, `can_ring`, `prompt` (`"empty"`, `"covered"` or `"unreadable"`), `maker_will_hear`, `closed` (`by`, `at_ms`, or nil), `stale` (section 9). |
| `muster.busy(participant)` | `"busy"`, `"free"` or `"unknown"`: whether a notice posted now would have to wait for the participant's turn to end. This is the answer `Busy` gives today, not the pane's state: an agent at work whose hooks fetch its messages is `"free"`. Asking starts a question to the machine that knows; `busy.changed` follows. |
| `muster.person` | `in_reach` (boolean), `name`. |
| `muster.machine` | `id`, `name` of this daemon's machine. |
| `muster.now_ms()` | Wall time from the `Clock`. |
| `muster.config` | This plugin's settings at the root, read-only. |
| `muster.api_version` | The plugin API version. |
| `muster.plugin` | `name`, `version`, `source`. |

A holding's `pane_facts` is present when the member's daemon can supply it. It includes
`activity`, `state_since_ms`, `agent_starting`, maker names, unread input, grid and zoom details,
and the detection rule and shapes when they explain a held wake. The daemon assigns a
`revision` when those facts change. The pair of `epoch` and `revision` identifies the observation
across reconnects. A holding about a local pane can include a live sample of `drawn_ms_ago`.
Screen redraws do not advance the revision or go out as holding updates.

A pane has these fields, all read-only:

| Field | |
|---|---|
| `id`, `callsign`, `name`, `title`, `directory`, `machine`, `owned` | As on the pane's record. |
| `harness`, `session` | The agent's harness and session id, or nil. |
| `state`, `state_source`, `since_ms` | `"working"`, `"blocked"`, `"idle"`, `"waiting"`, `"stuck"`, `"done"`, `"unknown"`, `"unreachable"`. |
| `activity` | The state without `done` (section 6.1). |
| `work_since_ms` | When the daemon saw a local helper enter `working`, or nil when the helper is in another state or its start time is unknown. |
| `block_since_ms` | When the current dialog opened, or nil when the daemon has no time for it. |
| `wait` | `reason`, `since_ms`, `ran_out`, or nil: a wait the agent declared. |
| `orphan` | `maker`, `since_ms` and `called`, or nil. Set while the pane is a helper whose maker closed and nobody kept or adopted it. An orphan restored without a record of the close has `since_ms = 0` and no `called`. |
| `context`, `rev` | The context generation (section 4.4) and the record's revision. |
| `rest_since_ms` | Since when the pane has been at rest without a break, or nil. "At rest" is the predicate `Session::close_with_maker` checks and `Panes::closing` reads today: no unread input, no declared wait, no restart under way, and an idle agent or, with none detected, the startup grace passed. It is nil while an agent is still expected. A change sends `pane.rest`. |
| `facts` | `context_used` (percent), `context_tokens`, `subagents`, `waiting`, `compacting`, `model`, `idle_since_ms`, `last_input_ms`. Each nil until the agent has said it. |
| `can` | `compact`, `clear`, `read_prompt`: what the harness's manifest allows. |
| `pending` | `"none"`, `"compaction"` or `"follow_up"`. |
| `turn` | `serial`, `typed_by`. |
| `unread` | `program`, `bytes`, or nil. |
| `maker`, `helpers`, `quiet`, `hidden` | |
| `maker_busy` | `free`, `busy` or `unknown`. The owning daemon checks local makers directly and exposes cached answers for remote ones. A guarded `tell_maker` checks a remote maker when a notice is due. |
| `facts.lifecycle_revision` | The revision identifying the helper facts in this snapshot. Pass it to `pane:tell_maker` to check the facts again before posting. |
| `last_post_ms`, `asked_since_post` | From the messaging service. |

`context_tokens`, `idle_since_ms` and the `events` stream are added by cards `a_3B65J1t32` and
`a_3B65JRAhI`. This document names them as the plugin sees them and leaves their wire shape to
those cards.

### 11.3 Acting

| Call | Intent |
|---|---|
| `pane:compact{ focus, then_prompt, expect_session, unless_pending, op }` | `Compact` |
| `pane:clear{ then_prompt, expect_session, unless_pending, op }` | `Clear` |
| `pane:type_when_ready(text, { as, expect_session, give_up_after, op })` | `TypeWhenReady`. `as` is `"ring"` (the default) or `"chore"`. |
| `pane:cancel(op)` | `Cancel` |
| `pane:close_orphan{ expect_rest_since_ms, op }` | `CloseOrphan`. The optional guard requires the same stretch of rest on the pane's daemon. |
| `muster.post{ to, group, body, delivery, alone, options, expect_session, unless_pending, op }` | `Post`. `to` is a pane, a participant's name, or a list of names in `group`. `delivery` is `'now'` or `'when-idle'`, against the group's own; left out, the group decides. |
| `pane:tell_maker{ body, expect_lifecycle_revision, delivery_key, op }` | `TellMaker`, about this helper. |
| `muster.tell_person{ body, about, options, key, block, orphaned_at_ms, delivery_key, op }` | `TellPerson`. For a notice about a closed maker, pass the maker as `about` and the observed close time as `orphaned_at_ms`. The daemon checks that the same close still has eligible orphans. |
| `muster.wake_again{ member, group, expect_first, op }` | `WakeAgain` |

Each returns the submission's `id`, or `nil, reason` when the intent could not be queued, so a
handler records that it asked only when it did. A call under an `op` still in flight returns that
submission's `id` and submits nothing. `muster.retry(ev)` sends again the submission an
`intent.done` with `lost` was about, and returns `true`, or `nil, reason` when it is declined
(section 6.2). `expect_context` is accepted wherever
`expect_session` is.

`TellMaker` and `TellPerson` can set a `delivery_key` to identify one post through handoff.
Use the same key and body when retrying a notice without a holding guard. The group's home remembers the post under
the plugin and sending machine for a day. The key is independent of the submission's `op`.
`then_prompt` is `then` in the request; `then` is a Lua keyword. `expect_session` takes a session id,
or `false` to require that the pane has no session; leaving it out sets no guard.

`muster.post` directed to one recipient in a group kept here accepts
`expect_holding = { group, member, first, epoch, revision, stale }`. The post is refused with
`holding_changed` when the cited holding has moved or the recipient has no message waiting.
For a member on a reachable linked daemon, the home confirms the first unread and the start of
the member's current activity with that daemon.
`unless_busy` holds the post until its recipient can hear it under the group's delivery policy.
`delivery_key` makes a retry acknowledge a post the home already saved. With `expect_holding`,
the key names a notice for the same group, member, first unread and recipient. A retry can use
a fresh explanation if the observed holding changed before the first post was saved.

`muster.tell_person` with `expect_holding` checks the holding on the pane's daemon, including
whether a prompt that was covered still is. A retry for a changed dialog or holding may
acknowledge a saved notice at the group's home.
When a plugin supplies a delivery key and a dialog's `block` time, a guarded person notice
uses that dialog as its delivery identity. Escalation and the long-dialog watch can both
acknowledge the same notice if either lost the reply.
`unless_holding = true` refuses while the pane has a message waiting. These options are
carried on the existing person notice request along with `delivery_key`.

### 11.4 State, timers, publishing

| Call | |
|---|---|
| `muster.store`, `pane:store()` | Section 8.1. |
| `muster.duration_ms(text)` | Reads a duration with a unit and returns its length in milliseconds. |
| `muster.after`, `muster.schedule`, `muster.unschedule`, `muster.scheduled` | Section 8.3. |
| `pane:config()` | This plugin's settings resolved for that pane (section 13). |
| `pane:decorate(key, spec)`, `pane:undecorate(key)` | Section 12.3. |
| `muster.set_record(ns, key, value, [opts])`, `pane:set_record(...)`, `muster.delete_record(ns, key)` | Section 14.3. |
| `muster.emit(namespace, name, payload)` | Section 14.3. |
| `muster.log.debug`, `.info`, `.warn`, `.error(event, fields)` | Writes `plugin.<id>.<event>` to the run log. |
| `ui.banner`, `ui.pick`, `ui.input` | Section 12. |

### 11.5 Errors

A call with a wrong argument raises a Lua error naming the argument, which counts toward the
breaker: it is a bug in the plugin. A call that is well formed but refused by a cap (a record too
large, a rate limit) returns `nil, reason` and does not raise, because a plugin can reasonably
carry on.

### 11.6 The compaction plugin, as a worked example

This is the whole decision the `compaction` plugin makes. It is here to show that the primitives
cover section 3.1, and the port may write it differently.

```lua
-- Judges one pane. `used` and `context` come from the event when there is one, so that a report
-- is judged against the context it was about, and from the snapshot otherwise.
local function judge(pane, used, context)
  if not pane or not pane.owned then return end
  local s, cfg = pane:store(), pane:config()
  if s:get("context") ~= context then           -- a new session, a clear, a compaction, an agent
    s:set("context", context); s:set("crossed", false); s:set("nudged", false)
  end
  if not used or pane.facts.compacting then return end

  local at = cfg.compact_at
  if at and used >= at then
    if not s:get("crossed") then                -- asking again while one is in flight asks nothing
      pane:compact{ op = "threshold", expect_context = context, unless_pending = true }
    end
  else
    s:set("crossed", false)
    pane:cancel("threshold")                    -- the threshold moved or was turned off
  end

  local nudge = cfg.nudge_at
  local due = nudge and pane.can.compact and used >= nudge and (not at or used < at)
  if due and not s:get("nudged") then
    muster.post{ to = pane.id, alone = true, op = "nudge",
      expect_context = context, unless_pending = true,
      body = string.format(
        "Your context is %d%% full. Compact it yourself when you reach a good stopping point.",
        math.floor(used)) }
  elseif nudge and used < nudge then
    s:set("nudged", false)
  end
end

local function from_snapshot(pane)
  if pane then judge(pane, pane.facts.context_used, pane.context) end
end
local function everyone()
  for _, pane in ipairs(muster.panes{ owned = true }) do from_snapshot(pane) end
end

muster.on("pane.facts", function(ev)
  judge(muster.pane(ev.pane), ev.facts.context_used, ev.context)
end)
muster.on("pane.session", function(ev) judge(muster.pane(ev.pane), nil, ev.context) end)
muster.on("pane.agent", function(ev) judge(muster.pane(ev.pane), nil, ev.context) end)
muster.on("pane.moved", function(ev) from_snapshot(muster.pane(ev.pane)) end)
muster.on("config.changed", everyone)
muster.on("resync", everyone)
muster.on("daemon.started", everyone)

-- A flag is set when the daemon says what became of the request, never when it is submitted, so a
-- request dropped by a handoff or a restart leaves no flag and is asked again.
muster.on("intent.done", function(ev)
  if ev.outcome == "lost" then return muster.retry(ev) end
  local pane = muster.pane(ev.pane)
  if not pane or pane:store():get("context") ~= ev.context then return end
  if ev.op == "threshold" and ev.outcome ~= "cancelled" then
    pane:store():set("crossed", true)     -- done, refused or given up: once per crossing
  elseif ev.op == "nudge" and ev.outcome == "done" then
    pane:store():set("nudged", true)
  elseif ev.op == "nudge" and ev.reason ~= "pending" and ev.reason ~= "context_changed" then
    muster.after("1m", function() from_snapshot(muster.pane(ev.pane)) end)
  end
end)
```

How it keeps what the Rust does today:

| Today | Here |
|---|---|
| A threshold fires once per crossing. | `crossed`, set when the request's outcome arrives and reset when the context falls below the threshold or starts over. Until the outcome arrives the operation is in flight, and asking again under its name asks nothing. |
| A compaction queued and not typed is lost in a handoff or a restart. | It is asked again: `crossed` was never set, and `daemon.started` judges every pane. One the agent took raised the context generation, so nothing repeats it. |
| Turning `compact_at` off or raising it takes back a compaction not yet typed, and leaves one a person asked for (`Compaction::threshold_is`). | `config.changed` and `pane.moved` judge again, and `pane:cancel("threshold")` removes only this plugin's own queued work. |
| A person's ask outranks a threshold. | `unless_pending`, checked by the daemon when it carries the intent out. |
| No nudge at or above `compact_at`, none while a compaction waits, none to a harness that cannot compact. | `used < at` and `can.compact` in the handler, and `unless_pending` on the post, checked when it is carried out. |
| A refused nudge is tried again at the next context report. | `nudged` is set only by `done`. A nudge refused `pending` or `context_changed` is judged again by the change that frees it: a compaction that finishes changes the facts, and a new context sends `pane.session`. One refused for another reason is judged again a minute later, since `pane.facts` comes only when the facts change. |
| The flags reset when the session clears or switches, or the agent leaves, including a clear that keeps the session id. | The stored `context` generation is compared on every call, so a lost event costs nothing. |
| A pane that crosses twice gets two compactions. | Each call is a new submission (section 6.2); `op` only stops a second one while the first is in flight. |

The offline tests add a clear that keeps its session id and is lost with `t.drop_observations`, and
two crossings inside ten minutes. The cases in `tests/daemon/compactions.rs` that hold these rules
stay, among them
`a_change_of_threshold_leaves_a_compaction_somebody_asked_for` and
`turning_compact_at_off_takes_back_its_compaction_not_yet_typed`.

### 11.7 The wake plugin's delivery contract

`muster wake --in 20m --prompt "..."` schedules a prompt to be typed into a pane later. The
primitives give it this contract, and the wake card builds to it:

| Moment | What happens |
|---|---|
| The command runs | It stores a timer with a stable pane ID and sequence as its key. The command prints the ID and resolved time after saving. |
| The timer is due | The handler saves a durable backstop and asks `pane:type_when_ready` with the timer's operation key. Readiness has a 30-minute budget once the wake has its turn. |
| Another line is waiting, or a restored pane has yet to report its agent | The wake retries while its readiness budget lasts. On the same pane, the earliest due wake tries first. |
| Delivery ends | `done` and `cancelled` remove the wake. A terminal refusal or timeout also tells the person why. |
| A delivery outcome is lost | The plugin retries the same submission where possible. If the saved backstop fires after a restart, it can submit the wake again. |
| The pane closes | The timer waits for reopen. `pane.forgotten` drops it. |
| The harness session changes | The wake follows the pane. `--same-session` guards it against the session ID captured when it was scheduled. |
| A person cancels the wake | The timer is removed. If a line may be in flight, the plugin asks the readiness gate to cancel its operation. A line already dispatched may still reach the agent. |

A pending record shows the earliest wake's time, whether delivery is waiting, and the number
of wakes for the pane. The badge is rebuilt from the timers after load. Neither includes text
the agent will receive.

The guarantee is at least once. A daemon that crashes after the agent took the line and before the
plugin unscheduled the key types the prompt again when the backstop fires: the memory of
submissions does not survive a restart. We accept that: the other choice is a wake that can vanish,
and a prompt typed twice is visible to the person where a wake that never came is not.

### 11.8 Policies for new conversations

Declare group defaults once during plugin initialization. Both `default` and `named` are optional.
The named rules apply when `group new` or `join` creates a group with that name, ignoring ASCII
case. A group an addressed post or a Muster notice creates uses the general default.

```lua
muster.group_defaults{
  default = { delivery = "when-idle" },
  named = { review = { delivery = "now", urgent = { "director", "@human" } } },
}
```

Each policy takes the same fields as a policy file. An omitted field takes the daemon's default
for that field. An empty list of recipients, roles or members is allowed. A misspelled field,
invalid name, or duplicate group name in a declaration fails to load the plugin. Write names as
the group's home sees them, including `name@machine` for a remote participant. Use `*` and
`@human` as in a policy file.

The most recently loaded provider in plugin order wins for each named rule and for the general
default. A named rule takes precedence over the general default. An explicit `group new --policy`
takes precedence over all declarations. Group creation uses the daemon's default before the first
declaration is published or when no running plugin supplies a policy. A fresh remote daemon receives
user plugins and settings when a window attaches. Declarations read root plugin settings during
initialization. To update a declaration from changed settings, let the runtime reload the plugin.
A plugin that listens for `config.changed` keeps the declaration it made when it loaded.

The home daemon checks admission and the first post against the chosen policy before creating a
group. It records the starting policy with the group, so a reload or restart of a plugin changes
only the settings of future groups. To change a group that exists, use `group set`, `pause`, or
`resume`. Replicas use the policy committed by the group's home.

## 12. The three UI slots

A plugin reaches the person through three slots and no layout language. A plugin that needs a
richer view opens a canvas.

### 12.1 `ui.banner`

```lua
ui.banner{ key = "disk", body = "**Build disk is 95% full.**", options = { "Clean", "Ignore" },
           about = pane.id }
```

This is `muster.tell_person` under another name: the banner Muster already draws is a message for
the person, with Markdown and `--option` buttons (MIP-9), and a plugin's banner is such a message
from `@muster`. We do not add a second kind of banner. The stored message records the plugin's id
(`via_plugin` on the message, replicated to other machines with it), and `Banner` in
`proto/muster.proto` copies it so the shell can say which plugin spoke.

An answer to a banner is, today, the person's reply to one message: `ReplyToBanner` in
`proto/muster.proto` names the group and the message's `seq`, and carries the answer picked with
`PickBannerAnswer`. The reply is stored by the group's home, which may not be the daemon the plugin
ran on. So the message itself says whose banner it is: it stores `PluginBanner`, the plugin, the
`key` and the machine that raised it (section 17.2), and that travels wherever the message does.

Each step is saved before the next can be seen from outside:

1. **Raising.** Before it stores the message, the raising daemon gives the banner an `id`, unique
   for good, and writes `banners: { "<key>": { id } }` into the plugin's store file, saved at once.
   `PluginBanner` carries the `id`. A daemon that crashes after this cannot tell, from a pending
   entry with no completion, whether the message was stored: a group's home elsewhere may hold it.
   So at start it does not remove the entry. It asks the place the message would be for a message
   carrying that `id`, keeps the entry if there is one, and posts the banner again under the same
   `id` if there is not. Posting under an `id` a message already carries stores nothing.
2. **Answering.** The daemon that stores a reply to such a message delivers the answer to the
   machine named: to itself directly, to another with `plugin.banner_answered` over the link.
3. **Receiving.** The raising daemon matches the answer on the `id`, not the key, so an answer to
   an earlier banner never lands on a later one that reused its key. It moves the entry to
   `banner_answers` in the same store file, with what was picked and typed, saves, and only then
   acknowledges. An answer whose `id` it does not have pending is acknowledged and dropped.
4. **Marking.** The storing daemon marks the reply delivered when the acknowledgement arrives. A
   reply not yet marked is sent again whenever the link comes up and at start.
5. **Consuming.** The worker delivers `banner.answered` from `banner_answers` and removes the entry
   after the handler returns without an error, in the same save as what the handler wrote. A crash
   in between delivers it again at load, as a durable timer is (section 8.3).

An answer given while a link was down, or before either daemon restarted, therefore reaches the
plugin, at least once.

The conversation is append-only, so a banner cannot be replaced. Raising a `key` whose banner is
still unanswered returns `nil, "pending"` and raises nothing. A banner about a quiet pane that is
not a helper is refused (section 6.2). A plugin may raise 6 banners a minute.

### 12.2 `ui.pick` and `ui.input`

```lua
ui.pick{ title = "Wake in", items = { { id = "10m", label = "10 minutes" }, ... },
         on_pick = function(item) ... end, on_cancel = function(why) ... end }
ui.input{ title = "Prompt", placeholder = "What to say", on_submit = function(text) ... end }
```

These open in the omni bar (`omni-bar-actions`). They are allowed only inside an action or command
that a person started from a window, where `ctx.interactive` is true. A listener or timer that
calls them gets an error: a background plugin does not get to put a prompt in front of the person.
For that it has the banner.

A prompt belongs to the invocation that opened it. `RunPluginAction` and `RunPluginCommand` carry
`interactive` and an `invocation` id the window chose, and the daemon remembers which connection
sent each. It sends `PluginPrompt`, with that `invocation`, on that connection only, and accepts
`AnswerPluginPrompt` only from it (section 17.1). No prompt crosses a link: an action forwarded to
another machine runs with `ctx.interactive == false` (section 14.1).

The callback runs as a handler of its own, under its own budget. A prompt is cancelled with
`"timeout"` after 5 minutes, `"closed"` if the connection ends, `"reloaded"` if the plugin reloads
(its callbacks went with the old state), and `"replaced"` if the plugin opens another: one prompt
per plugin at a time.

### 12.3 Pane decorations

```lua
pane:decorate("wake", { badge = "⏰ 17:15", tone = "info" })
pane:decorate("build", { status = "building", progress_percent = 40 })
pane:decorate("why", { subtitle = "waiting on the release pipeline" })
pane:undecorate("wake")
```

A decoration is keyed by (plugin, key) and has one of three kinds, with these meanings for the
shell:

| Kind | Where | Limits |
|---|---|---|
| `badge` | After the callsign in the agent list row, and in the pane header. | 24 characters. |
| `subtitle` | The row's second line, after Muster's own subtitle when there is room. | 120 characters. |
| `status` | The pane header's right side, with an optional progress bar. | 48 characters, `progress_percent` 0 to 100. |

`tone` is `neutral`, `info`, `ok`, `warn` or `error`, and the shell maps it to its own colors. A
plugin sets no color.

A pane holds at most 4 decorations from one plugin and 12 in all. The shell draws at most two
badges and one subtitle and says how many more there are. Which two is the order plugins loaded in.

Decorations are on the pane's record (`Pane.decorations` in the daemon protocol and the API,
section 17), so `muster window --json` and every API client see them, they cross a handoff with the
pane, and a mirrored pane shows its owner's decorations. They are not persisted across a daemon
restart, and a reload drops them: `init.lua` declares them again from its store. Decorations never
change a pane's state, and `muster window` prints them on a line of their own.

Drawing them is the shell's work and belongs to the cards that build it. This section fixes what
each kind means and its limits, so the daemon, the API and the shell agree.

## 13. Configuration

`config.toml` gains two root keys, `plugins` and `lua`, and one key inside `[harness.<name>]` and
`[[directory]]`.

```toml
[lua]
memory_mib = 16
handler_instructions = 10000000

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

**Checking.** `muster-core`'s `config::parse` keeps refusing unknown keys. For `[plugins.<name>]`
it needs to know which keys `<name>` declares, so `parse` takes the set of `plugin.toml`
`[settings]` tables the app has read. A key a plugin did not declare is refused. A table for a
plugin that is not installed is refused. `enabled` is accepted for every plugin. The `user` plugin
declares nothing, so `[plugins.user]` takes any keys, which is the one place an unknown key passes:
there is no `plugin.toml` to check it against.

**Resolving.** Each key resolves on its own, most specific first: the pane's own value, then each
`[[directory]]` holding the pane's directory (longest path first), then `[harness.<name>]`, then
`[plugins.<name>]`, then the default in `plugin.toml`. This is `Placed` in the daemon's
`plugins/settings.rs`, and it stays in Rust: it is the rule `compaction-thresholds-scoping`
records, applied to every plugin. `pane:config()` returns the result, and `muster.config` the root
table.

**A pane's own value.** `muster plugin set --pane otter compaction.compact_at 90` sets it, and
`--unset` removes it. The daemon checks it against the plugin's `plugin.toml` and keeps it on the
pane's record (`Pane.plugin_settings`) for as long as the pane lasts.

**Compaction's existing keys.** `compact_at` and `compact_nudge_at` at the root, in
`[harness.<name>]` and in `[[directory]]` are replaced by `plugins.compaction.compact_at` and
`plugins.compaction.nudge_at` in the same three places. Muster is before 1.0 and keeps no alias.
`muster pane compaction` stays as a core verb and is a short form of `muster plugin set`. This
revises `compaction-thresholds-scoping` (level `none`). The daemon still publishes what each
pane's two thresholds come to and where each was set (`Pane.compaction`), which `muster window`
and `muster pane compaction` show; it reads them from the plugin's resolved settings.

**The timing constants.** Each port turns its feature's constants into settings with today's values
as defaults: `plugins.helpers.settle = "10s"`, `plugins.stalls.after = "2m"`, and so on. The
`MUSTER_DAEMON_*_MS` environment variables for those features go, and the integration tests push
settings instead (section 15.3).

**Read-only.** Lua gets settings as plain tables that raise on assignment. Nothing a plugin does
writes `config.toml`. A plugin that wants a value the person can change at runtime keeps it in its
store and offers an action to set it.

## 14. Actions, commands, and the daemon API

### 14.1 Actions

```lua
muster.action("snooze", {
  title = "Snooze this pane's wake",
  args = { minutes = { type = "int", default = 10 } },
  pane = "optional",                 -- "none", "optional" or "required"
}, function(ctx)
  -- ctx.args, ctx.pane, ctx.interactive, ctx.caller ("omni", "key", "cli", "api", "plugin")
  return { text = "Snoozed 10 minutes." }
end)
```

An action's id is `<plugin>.<name>`. It can be run four ways, all of which reach
`Runtime::run_action`:

- **The omni bar**, which lists actions from the attached daemons by title and qualified ID.
- **A keybinding**: `[keymap]` binds a chord to `action:<plugin>.<name>`.
- **The CLI**: `muster action run wake.snooze [--pane otter] [minutes=20]`, and
  `muster action list`. It asks the daemon directly, so it works with no window.
- **The API**: `plugin.run_action` (section 17.2).

An action or command given a pane runs on the daemon that owns the pane, so that what it stores and
schedules lives where the pane does. A daemon asked to run one for a pane it only mirrors forwards
the request over the link as `plugin.run_action` or `plugin.run_command`, which join the requests
an `ApiFrame` connection serves (section 17.2), and relays the answer. A forwarded invocation is
never interactive and reads as `ctx.caller == "api"` on the receiving daemon. If its `Features` do not list the request, the caller is told the
other machine's Muster is older than plugins. An action returns `{ text, json, exit }` or a string,
or raises. It has the handler budget of section 7.2, so an action that needs longer starts the work
and returns.

Omni bar selections and keybindings use the focused pane when the action accepts one and apply
the action's defaults. Use `muster action run` to pass additional arguments. A pane-free selection
runs on the daemon shown in its row, and a pane-free keybinding runs on the focused pane's daemon
or the local daemon when no pane has focus. The CLI lists actions on the pane's daemon, or the
local daemon outside a pane. Every invocation is non-interactive until Lua prompts ship.

### 14.2 CLI commands

```lua
muster.command("wake", {
  summary = "Wake a pane's agent later",
  flags = {
    ["in"] = { type = "duration", help = "How long from now" },
    at = { type = "time", help = "A clock time today or tomorrow, as HH:MM" },
    prompt = { type = "string", required = true },
    pane = { type = "pane", default = "current" },
  },
  subcommands = {
    list = { summary = "List pending wakes", run = function(ctx) ... end },
    cancel = { args = { { name = "id", type = "string" } }, run = function(ctx) ... end },
  },
  run = function(ctx) ... end,
})
```

Types are `string`, `int`, `number`, `bool`, `duration`, `time`, `pane`, and `enum` with `values`.
`ctx` is an action's `ctx` plus `flags`, `cwd` and `json` (whether `--json` was given). `run`
returns what an action returns, including a `stderr` string if needed.

**How the CLI finds it.** `What` in `crates/muster-cli/src/args.rs` gains a variant marked
`#[command(external_subcommand)]`, which clap matches only when no core verb matched. Core verbs
therefore win by construction, as `lua-ui-and-cli-surfaces` requires, and a plugin that registers
`pane` is reported in `muster plugin status` as shadowed and never reached. Registering any name
from the ruling's list, or any other verb `What` holds, is that case.

The CLI sends the raw arguments, its working directory and `$MUSTER_PANE` to the daemon named by
the pane's `$MUSTER_DAEMON`, or this machine's daemon outside a pane, as `RunPluginCommand`
(section 17.1). The daemon parses them against the spec and runs the handler. Parsing in the
daemon means one parser, and a CLI older than a particular plugin can still run it. The daemon resolves a declared
`--pane` of type `pane` to its owner and sends the original arguments and canonical pane ID
there over the API. The owner interprets time values with its own clock. Calls without a target
run on the daemon the CLI reached. The answer carries stdout, stderr, an exit status and optional
JSON, at most 1 MiB in all.

**Help with no daemon.** The CLI caches every daemon's command specs at
`~/.muster/state/plugin-commands/` when fetching that daemon's command catalog.
`muster wake --help`, `muster --help` and `muster completions` use the cache when no daemon answers.
Help labels cached results. Running a command needs the daemon.

Two plugins that register one name: the later in layering order wins, and the other is reported.

### 14.3 Records and events on the daemon API

```lua
muster.set_record("wake", "next", { at_ms = t, prompt = p }, { persist = true })
pane:set_record("wake", "pending", { count = 2 })
muster.delete_record("wake", "next")
muster.emit("wake", "fired", { pane = pane.id })
```

A record is identified by (daemon, plugin, namespace, key, pane or none). The plugin's id is always
part of the identity, so a plugin cannot write another plugin's record or anything Muster's own
typed fields hold. Records are a new topic, `PLUGINS`, on the MIP-10 API: `api.subscribe` returns
every current record in its snapshot, and each change after it as an event, so a client that joins
late sees what an early one does.

The value is one JSON value, carried as a string (`string json` in the schema). We chose a JSON
string over a typed protobuf value because a client in any language already has a JSON parser, and
because the value's shape is the plugin's business, not the schema's. The cost is that the API
cannot describe a record's fields, which is true of any plugin-defined value.

| Cap | |
|---|---|
| A record's value | 16 KiB |
| Records per plugin | 256 |
| All of a plugin's records | 256 KiB |
| All records on one daemon | 2 MiB, so a snapshot that holds them all stays far under the 16 MiB a frame may hold |
| Record writes per plugin | 20 a second, burst 40 |
| An event's payload | 16 KiB |
| Events per plugin | 20 a second, burst 40 |

Past a cap the call returns `nil, reason` and the daemon logs `plugin.rate_limited` at most once a
minute per plugin.

`persist = true` keeps the record in the plugin's store file, and it is published again at load
before `init.lua` runs. Plugin records leave the subscription when that plugin unloads. A pane's
records leave when the pane closes. Its durable records return on reopen, and the daemon forgets
them when the pane can no longer reopen.

`muster.emit` is fire and forget: subscribers on `PLUGINS` receive it, other plugins receive it as
`plugin.<id>.<namespace>.<name>`, and nobody who was not connected ever sees it.
`muster events --json` prints both records and events. Subscribe to the daemon that runs the plugin
to read its records.

## 15. Testing

### 15.1 `muster plugin check`

`muster plugin check <dir>` reads `plugin.toml`, compiles every `.lua` file, runs `init.lua` in a
real state against a `Host` that refuses every intent, and reports what it registered: listeners,
timers, actions, commands, with any error. It needs no daemon. `./dev` runs it over `plugins/`.

### 15.2 `muster plugin test`

`muster plugin test <dir>` runs each `tests/*.lua` file in a fresh `Runtime` with a `FakeClock`, an
in-memory `PluginStore`, and a `Host` that records. Nothing sleeps and nothing touches the network
or the disk.

```lua
local t = require("muster.test")

t.case("compacts once per crossing", function()
  t.config{ compact_at = 80 }
  local otter = t.pane{ callsign = "otter", harness = "claude", session = "s1", state = "idle" }

  t.facts(otter, { context_used = 81 })
  t.expect_intent{ intent = "compact", pane = otter, expect_session = "s1" }

  t.facts(otter, { context_used = 85 })
  t.expect_no_intent()

  t.facts(otter, { context_used = 40 })
  t.facts(otter, { context_used = 82 })
  t.expect_intent{ intent = "compact", pane = otter }
end)
```

| Call | |
|---|---|
| `t.pane{...}`, `t.group{...}`, `t.close(pane)`, `t.forget(pane)` | Build the world. `t.pane{ machine = "devenv", owned = false }` makes a mirrored pane. |
| `t.group_default([name])` | Reads the plugin's declared policy for that group or the general default. Returns nil when neither is declared. |
| `t.state(pane, to, source)`, `t.facts(pane, {...})`, `t.session(pane, id, change)`, `t.turn(pane, {...})`, `t.orphan(pane, maker)` | Change a pane. |
| `t.lifecycle(pane, {...})` | Change a helper's observed facts, update its lifecycle revision and deliver the observation. |
| `t.post{...}`, `t.read(member, group, through)`, `t.holding(member, group, {...})`, `t.busy(participant, answer)`, `t.reach(in_reach)` | Change messaging. `t.read` part way moves a member's first unread message. |
| `t.link(machine, up)` | Take a link down or bring it up: mirrored panes become `unreachable`, holdings from that machine `stale`, and intents for it end `refused` or `lost` as `t.lose_next()` chooses. |
| `t.emit(name, payload)` | Another plugin's event, `plugin.<id>.<namespace>.<name>`. It cannot forge a daemon's observation. |
| `t.drop_observations(n)` | Lose the next `n` observations and deliver `resync`, as a full queue does. |
| `t.handoff()`, `t.handoff_refused()` | Quiesce, export, and either load a fresh `Runtime` from the import or resume this one (section 8.2). |
| `t.advance(duration)` | Move the clock and run every timer that comes due. |
| `t.config{...}`, `t.pane_config(pane, {...})` | Set the plugin's settings. |
| `t.expect_intent{...}`, `t.expect_no_intent()`, `t.intents()` | Assert on what the plugin asked for since the last assertion. |
| `t.finish(op, outcome, [reason])` | Answer an intent, delivering `intent.done`. |
| `t.posted()`, `t.records()`, `t.decorations(pane)`, `t.logged()` | Read what the plugin published. |
| `t.restart()` | Unload and load again with the same store and clock, as a daemon restart does, raising each pane's `context` once. |
| `t.run_action(name, args)`, `t.run_command(argv)` | Invoke as a person would. |

Every fixture call changes the fake host's world and delivers the observations a daemon would
send for that change, together and in the daemon's order. A test cannot put the snapshot and the
events out of step, except through `t.drop_observations`. Each `t.case` runs in a fresh `Runtime`
with an empty store and the clock at a fixed start.

The command prints one line per case, exits 1 on a failure, and takes `--json`. The same runner is
a library, `muster_lua::testing`, so a Rust test in `crates/muster-lua` runs every built-in
plugin's `tests/` in the gate.

### 15.3 How a port keeps its feature's tests

`lua-agent-plugins` says a port never weakens tests. Each feature has two kinds today, and each has
a home after the port:

| Today | After the port |
|---|---|
| Unit tests that call a pure `judge` with explicit times: `makers.rs`, `stalls.rs`, `compaction.rs`. | The same cases as `tests/*.lua` for the plugin, driving the fake clock. Each Rust case that is removed names the Lua case that replaced it in the port's commit. |
| Integration tests against a real daemon and a fake agent: `tests/daemon/compactions.rs`, `doorbell.rs`, and the cases in `linked.rs` that cover a helper's pair group, a busy maker elsewhere and a stall across machines, among them `a_stall_on_the_far_machine_is_told_in_a_group_kept_on_the_near_one`. Handoff cases too. | Unchanged in what they assert. They run against the daemon with its built-in plugins loaded, which is the default. Timings they shrank through `MUSTER_DAEMON_*_MS` are pushed as plugin settings: `muster_harness::Daemon` gains `start_with_plugin_settings`. |
| The `--claude-code` and `--codex` tiers compacting through the daemon. | Unchanged. |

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

The Lua API is registered from one Rust table in `crates/muster-lua/src/reference.rs`:

```rust
pub struct Entry {
    pub path: &'static str,        // "muster.on", "pane:compact", "ev:pane.state"
    pub kind: EntryKind,           // Function, Method, Field, Event, Setting
    pub signature: &'static str,
    pub summary: &'static str,
    pub since: u32,                // the plugin API version that added it
    pub example: Option<&'static str>,
}
pub const API: &[Entry] = &[ /* ... */ ];
```

A test asserts that every name a fresh state exposes has an entry and every entry names something
that exists, so the reference cannot drift from the code in either direction. Every example is
compiled by the same test.

`./dev` renders the table to `docs/cli/plugins.md`, and the gate fails when the file on disk is not
what the table renders, the way it does for `licenses/THIRD-PARTY.md`. `muster docs plugins` prints
it, since `muster docs` embeds every file in `docs/cli/`. The generated file holds the reference
only. How to write a plugin, with the examples from this document, is a hand-written section above
the generated part, between markers the generator leaves alone.

## 17. Wire formats

Field numbers are the builder's to assign. Names, types and the version each needs are fixed here.

### 17.1 Daemon protocol, 1.20

```proto
// SessionRequest
message SetPlugins {
  repeated PluginSource sources = 1;
  // The [plugins] and [lua] tables, and every scoped plugins.* table, as one JSON object.
  string settings_json = 2;
  // Who pushed: the app's machine name, for `muster plugin status`.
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
  PluginCaller caller = 4;        // OMNI, KEY, CLI, API, PLUGIN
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

// PaneRequest.Compact and .Clear
optional string expect_session = <n>;
bool expect_no_session = <n>;
optional uint64 expect_context = <n>;
bool unless_pending = <n>;
optional string operation = <n>;   // the operation's key; with `cancel`, the one to take back
bool cancel = <n>;

// PaneRequest: the other intents on a pane
TypeWhenReady type_when_ready = <n>;   // text, typed_as, the guards, give_up_after_ms, operation
CloseOrphan close_orphan = <n>;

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
  bool maker_will_hear = 13;
  optional PaneClosed closed = 14;   // by, at_ms
  uint64 epoch = 15;              // raised each time the link comes up
}
message MemberHoldingsEnd { uint64 epoch = 1; uint32 count = 2; }   // also a PeerFrame

// PeerFrame: a step of an intent carried here ended after its answer (section 4.5)
IntentEnded intent_ended = <n>;
message IntentEnded { uint64 submission = 1; string step = 2; string outcome = 3; string reason = 4; }

// PeerCall.Muster: a plugin's post, under its submission (section 6.2)
optional MsgRequest.Operation operation = <n>;
```

`version.rs` in `muster-daemon-proto` gains `pub const PLUGINS: u32`, and the client refuses each of
these locally against an older daemon through `too_old`. An intent, an action or a command for a
pane elsewhere travels as an API request over `ApiFrame`. `MemberHolding` and `MemberHoldingsEnd`
are the new peer frames, with `IntentEnded`, and a daemon sends them only to a peer at `PLUGINS`
or later: an older one would drop them unread (section 9 says what that pair loses).

### 17.2 MIP-10 API

Records, events, `plugin.run_action`, `plugin.run_command`, and pane decorations ship on API
0.8. The schema in `proto/muster_api.proto` gives their allocated fields. Banners below are
planned.

```proto
enum Topic { /* ... */ TOPIC_PLUGINS = <n>; }

message Snapshot { /* ... */ repeated PluginRecord plugin_records = <n>; }

message PluginRecord {
  Source source = 1; string plugin = 2; string namespace = 3; string key = 4;
  optional string pane = 5; string json = 6; uint64 set_at_ms = 7;
}

// Event
PluginRecord plugin_record_set = <n>;
PluginRecordRemoved plugin_record_removed = <n>;    // the same identity, no value
PluginEvent plugin_event = <n>;
message PluginEvent { string plugin = 1; string namespace = 2; string name = 3; string json = 4; uint64 at_ms = 5; }

// Requests
message RunPluginAction { string action = 1; string args_json = 2; optional string pane = 3; }
// answered with PluginActionOutcome: stdout, stderr, exit, optional json
message RunPluginCommand { repeated string argv = 1; string cwd = 2; optional string pane = 3; bool json = 4; }
// answered with: string stdout, string stderr, int32 exit, string json
message TypeWhenReady {
  string pane = 1; string text = 2; TypedAs typed_as = 3; uint64 give_up_after_ms = 4;
  optional string expect_session = 5; bool expect_no_session = 6;
  optional uint64 expect_context = 7; optional string operation = 8;
}
message CloseOrphan { string pane = 1; optional string operation = 2; }
message WakeAgain { string group = 1; string member = 2; uint64 expect_first = 3; optional string operation = 4; }
message TellPerson {
  string body = 1; optional string about = 2; repeated string options = 3;
  optional uint64 block_since_ms = 4; PluginBanner banner = 5; optional string operation = 6;
}
// Each is answered with an IntentOutcome: the steps ended so far, each with its outcome and
// reason, and whether one is still pending.
// `operation` is the plugin's name for the work, which `cancel` takes back. Every one of these
// requests, CompactAgent and ClearAgent included, also takes a `Submission { id, plugin }`: the
// id is what the daemon remembers an outcome by and a retry repeats, and `plugin` is honored only
// from another machine's daemon. Steps that end after the answer are pushed to that daemon as
// `IntentEnded` (section 17.1); a program asks again under the same submission to learn them.

// Pane
StateSource state_source = <n>;
uint64 context = <n>;
optional uint64 rest_since_ms = <n>;
repeated Decoration decorations = <n>;

// CompactAgent and ClearAgent
optional string expect_session = <n>; bool expect_no_session = <n>; bool unless_pending = <n>;
optional uint64 expect_context = <n>; optional string operation = <n>; bool cancel = <n>;

// Message: set on a message a plugin raised as a banner
message PluginBanner { string plugin = 1; string key = 2; string machine = 3; uint64 id = 4; }
// Request, daemon to daemon: the person answered such a message
message PluginBannerAnswered { PluginBanner banner = 1; string group = 2; uint64 seq = 3; optional uint32 picked = 4; string text = 5; }
```

The four intent requests exist so that a daemon can carry a plugin's intent to the machine that
owns its subject, and any API client may send them too. An `ApiFrame` connection serves them,
`plugin.run_action`, `plugin.run_command` and `plugin.banner_answered`, beside the pane requests it
serves today. `PluginBanner` is honored only on an `ApiFrame` connection, where the sender is
another daemon: from any other client it is ignored, so a program cannot post as a plugin.

`Features` lists every one of these under `requests` and `PLUGINS` under `topics`. `pane.compact`
and `pane.clear` are listed today, by daemons that would drop a guard unread, so the guards get a
name of their own: `Features` lists `pane.guards` under `requests` on a daemon that honors
`expect_session`, `expect_context`, `unless_pending`, `operation` and `cancel`. A daemon carries an
intent to another machine only if that machine's `Features` list the request, and `pane.guards`
too when the intent has a guard. Otherwise it ends the intent `refused` with `unreachable` and logs
that the other machine's Muster is older.

### 17.3 The shell seam (`proto/muster.proto`)

`RosterPane` and `PaneStateChanged` gain `repeated Decoration decorations`. `Banner` gains `string
via_plugin`, the plugin named in the message's `PluginBanner`. Two messages carry a prompt to the
omni bar and its answer back, shaped as `PluginPrompt` and `AnswerPluginPrompt` above, and the core
gives each the window that sent the invocation. A request carries `RunAction { action, args_json,
pane }` from the omni bar or a keybinding, and the core fills in `caller`, `interactive` and
`invocation`.

### 17.4 Files

| Path | Holds |
|---|---|
| `<data>/plugins/<name>/` | Built-in plugins, in the daemon's data directory. |
| `~/.muster/daemon/<install>.plugins/state/<plugin>.json` | Each plugin's store (section 8.1). |
| `~/.muster/daemon/<install>.plugins/code/` | Pushed plugins and `manifest.json` (section 10.2). |
| `~/.muster/plugins/<name>/` | A person's own plugins, on the machine the app runs on. |
| `~/.muster/init.lua` | The `user` plugin. |
| `~/.muster/state/plugin-commands.json` | The CLI's cache of command specs (section 14.2). |

## 18. The run log

Every record names the plugin. Warn and error records carry `impact` and `check`, as the daemon's
other warnings do.

| Event | Level | Fields beyond `plugin` and `source` |
|---|---|---|
| `plugin.loaded` | info | `version`, `listeners`, `timers`, `actions`, `commands`, `took_ms` |
| `plugin.load_failed` | error | `error`, `at` (file and line) |
| `plugin.not_loaded` | warn | `reason` (`needs_api`, `shadowed`, `disabled`, `store_newer`) |
| `plugin.unloaded` | info | `why` |
| `plugin.handler.error` | warn | `handler`, `kind`, `error`, `at`, `failures` |
| `plugin.handler.timeout` | warn | `handler`, `limit` (`instructions` or `wall`), `failures` |
| `plugin.handler.disabled` | error | `handler`, `failures`, `last_error` |
| `plugin.memory_exceeded` | error | `limit_bytes` |
| `plugin.intent` | info | `intent`, `op`, `pane` or `group`, `guards` |
| `plugin.intent.done` | info | `intent`, `op`, `step`, `outcome`, `reason`, `took_ms` |
| `plugin.intent.dropped` | warn | `intent`, `op`, `why` (`stopping`, `handoff`) |
| `plugin.resync` | warn | `dropped` |
| `plugin.timer.dropped` | warn | `key`, `attempts`, `error` |
| `plugin.action` | info | `action`, `caller`, `pane`, `exit`, `took_ms` |
| `plugin.command` | info | `command`, `pane`, `exit`, `took_ms` |
| `plugin.rate_limited` | warn | `what`, `limit` |
| `plugin.observations.dropped` | warn | `dropped`, `queued` |
| `plugin.store.corrupt`, `.write_failed` | warn | `path`, `error` |
| `plugin.push.accepted`, `.refused` | info, warn | `pushed_by`, `plugins`, `bytes`, `reason` |
| `plugin.print`, `plugin.<id>.<event>` | info or as called | What the plugin wrote. |

A command's arguments and an action's `args` are not logged: a prompt typed to `muster wake` is the
kind of text the run log promises not to hold. `plugin.handler.*` is logged for the first failure
and each one that changes the breaker's state, not for every failure of a handler on a 1-second
timer.

## 19. `muster plugin`

`plugin` is a core verb.

| Command | |
|---|---|
| `muster plugin list` | Every plugin on every attached daemon: name, version, source, health, what it shadows. |
| `muster plugin status [name]` | Health and the problem sentence, counts of handlers, memory, who pushed, disabled handlers with their last error. `--json`. |
| `muster plugin reload [name]` | Push and load again. Prints each `LoadReport`. |
| `muster plugin disable <name>`, `enable <name>`, `disable --all-user` | Until the daemon restarts. |
| `muster plugin set [--pane P] <plugin>.<key> <value>`, `--unset` | A pane's own setting. |
| `muster plugin forget <name>` | Delete a removed plugin's store file. |
| `muster plugin check <dir>`, `muster plugin test <dir>` | Section 15. No daemon. |

## 20. Building it

### 20.1 Order

Each step is a card. Steps 1 to 4 are the runtime and have no card yet. The rest exist or are named.

1. **`muster-lua` on its own.** The `mlua` cross-build proof, the sandbox, budgets, the breaker,
   `Clock`, `PluginStore` in memory, the loader, `muster.on`, timers, the store API, the test
   library, `muster plugin check` and `test`. No daemon change. Ends with a toy plugin's tests
   passing in the gate.
   **Built**, as `crates/muster-lua`, with the toy plugin in its `tests/plugins/toy`. It differs
   from the signatures of section 4.2 in these ways, each of which step 2 builds on: `Host` has `retry`,
   which carries `muster.retry`; `Clock` has `utc_offset_s`, for `os.date` and a command's `time`
   argument; `Observation` has `to`, naming the one plugin it is for, and `name`, the full name of
   a `plugin.<id>.<namespace>.<name>` event; `World` lists the closed panes that can still be reopened, and
   its machine has a `home`; a handler's snapshot is taken at its first read; and an event from
   `muster.emit` reaches the other plugins inside the runtime, with a chain cut off at 256. A
   tripped breaker shows in `status()` and the log, and its banner waits for step 9. `./dev` does
   not run `check` over `plugins/` yet, because no built-in plugin exists until step 2.
2. **The daemon hosts it.** The worker, observations from `Session::emit` and messaging, the pane
   and messaging facts, `state_source`, the file-backed store and its handoff, built-in plugins in
   the data directory, `muster plugin list`, `status`, `disable`, the run log events. Protocol 1.21.
   **Built**, in `crates/muster-daemon/src/plugins/`, on protocol 1.20, which has not shipped. It
   differs from the sections above in these ways. The requests are `ListPlugins`,
   `PluginStatus`, `DisablePlugin`, `EnablePlugin` and `ForgetPlugin`, each its own field, in
   place of `ControlPlugins`; `muster plugin enable` and `forget` exist already. Observations are
   worked out by comparing each pane's record with the one last told, so `pane.facts` comes on
   a change of facts rather than on every report, and only `pane.opened`, `.closed`,
   `.forgotten`, `.state`, `.facts`, `.agent`, `.session`, `.unread`, `.moved`, `msg.posted`,
   `msg.read`, `resync` and `daemon.started` are sent. The pane's `context` generation and
   `MemberHolding` came with step 3.
   `Host::submit` refuses every intent with `unsupported`, and records and decorations reach no
   client.
3. **Intents.** `Compact`, `Clear` and their guards on the request and the API, `Post`,
   `TellMaker`, `TellPerson`, `WakeAgain`, `CloseOrphan`, `TypeWhenReady`, `Cancel`, `intent.done`,
   the threads that carry them, and `MemberHolding` between machines.
   **Built**, on protocol 1.20 and API 0.8, neither shipped. It differs from the sections above
   in these ways. The guards are one message, `Guards`, on the daemon's
   `Compact` and `Clear` and the API's `CompactAgent` and `ClearAgent`, rather than six fields on
   each, and Welcome lists `pane.guards`, `pane.context` and `msg.post.via_plugin`. The daemon
   protocol has no `PaneRequest` arm for `TypeWhenReady` or `CloseOrphan`: the `plugin-intents`
   thread calls the session itself, and nothing else asks for them. A person's compaction outranks
   a plugin's: while a person's ask or its follow-up is queued a plugin's is refused `pending`,
   and a person's ask replaces a plugin's, which ends `superseded`. `Cause` names no plugin, since
   the API has no event field for one, so the run log names it (`daemon.compact.asked`,
   `plugin.intent.done`). An intent with a `then` that is refused ends both its steps refused.
   Queued intents do not cross a handoff or a restart, and a handoff freezes them before it
   exports the plugins' state (section 8.2). The per-pane limit of 4 a minute counts
   each plugin's intents separately. A `Post` naming no group goes to its one recipient's own
   group, and guards on a post that is not to exactly one agent in a pane here are refused rather
   than ignored. A post for a group kept on another machine is refused `unreachable` unless that
   machine speaks 1.20, since an older one would post it without its answers, urgency and
   plugin, and it ends `lost` when that machine was asked and never answered. A `TellPerson` that
   ended `lost` leaves its dialog untold, so a retry tells the person at most once and a new
   submission may tell them twice. A `Post` naming no group, or a guarded one, to a pane on
   another machine ends `refused` with `unreachable`.
   An intent carried to another machine is an API request whose `Submission` names the plugin as
   well as the id, since that daemon queues a compaction as a plugin's, below a person's, and
   stores `via_plugin`; the name is honored only on a connection from another daemon. Its answer,
   `IntentOutcome`, lists every step ended so far, since one answered from memory can hold a
   `line` done and a `then` given up. A step that ends later comes back as the peer frame
   `IntentEnded`. Carried work skips the plugin's rates and its cap of 256, which its own daemon
   applied. A program's intent request about a pane on another machine is not carried across:
   the daemon asked answers it NOT_FOUND. The plugins see the panes mirrored from linked machines,
   with `owned = false`, but no observation about one is sent yet. Submission ids and
   `MemberHolding` epochs are taken from the clock, so a restart or a successor never reuses one.
   What members hold is worked out only while a plugin runs here or a linked machine that keeps a
   group with members here speaks `PLUGINS`. Besides section 6.2's reasons, an intent can be
   refused with `invalid`, for a line or post the daemon will not send, and `no_group`.
   `pane.block_since_ms` dates the pane's current dialog, which a Return or Esc at the dialog
   keeps. If a resumed agent first appears blocked, the timer starts when the daemon observes it.
   `busy` stays unknown, and `TellPerson`'s `key` is only logged until banners
   (step 9).
4. **Settings and pushed code.** `[plugins]`, `[lua]`, scoped resolution, `SetPlugins`, the cache,
   `init.lua`, reload, `muster plugin set`, the version checks.
   **Built** in part, after step 5, on protocol 1.20, which has not shipped. `SetPlugins` is
   answered with `Plugins`, as `ListPlugins` is, rather than `PluginsLoaded`, and its plugins are
   `PushedPlugin`s. The plugins worker checks a push, writes its generation and loads it, so being
   the one thread that does stands in for a mutex of its own. A push that changes no plugin's
   files reconfigures the runtime rather than reloading it; one that changes any reloads them all,
   with their stores. `settings_json` holds the settings placed as `config.toml` places them -
   `plugins`, `harness`, `directory` and `lua` - and the daemon resolves each key for each pane:
   the pane's own value, which `muster plugin set` gives it and its record keeps
   (`Pane.plugin_settings`), then the longest directory, then the harness, then the root
   (`plugins/settings.rs`). The app checks each key and its value against the `plugin.toml` of the
   built-in plugins in its daemon's data, of the installed packages' and of the local ones, and
   refuses the file for one nobody declares, as it does an unknown key; the daemon checks a
   pane's own value against the plugin it loaded. It pushes the packages' plugins, `init.lua` with
   the other `.lua` files beside it, the `plugins/` beside `config.toml` and the settings when it
   reads the file, and `ConfigWatcher` watches them. `[lua]` replaces the budgets of section 7.2,
   and a change to it loads every plugin again. A daemon older than `version::PLUGINS` is sent
   nothing, and `muster window` and `muster reload` say so. `muster plugin status` names who
   pushed what runs. `--no-scripts` and `MUSTER_NO_SCRIPTS=1` turn off every plugin that is not
   built in, as `disable --all-user` does.
5. **The compaction port** (`a_3B7OSXCYB`). Needs 1 to 4 and the pane facts card.
   **Built** before step 4, as `plugins/compaction/`, which `./dev` copies into the data directory
   as section 10.1 says. Its settings were at first the thresholds the daemon resolved from its
   own compaction rules; section 13's key move then made them `[plugins.compaction]`, and the
   rules, `SetCompactAt` and `SetCompactionRules`, went. It differs from the sections above in
   these ways. `pane.can` gains `compact_focus`,
   whether the compact line takes what to keep, which the nudge's wording needs. The decision is
   made on the plugins thread after the report is answered rather than inside it, and a change of
   threshold is judged at once rather than at the agent's next report. `nudged` crosses a
   handoff in the plugin's store, so the daemon protocol's `Pane.nudged` is gone. A restart
   raises every pane's context, so an agent past `nudge_at` is nudged once more after one, as
   before. The gate checks and tests every plugin in `plugins/` through a Rust
   test in `crates/muster-lua` rather than with `muster plugin check`, so a shipped plugin with
   no tests of its own fails it.
6. **Records, events and actions on the API** (`a_3B7OTP69P`), with `muster action`.
   **Built** on daemon 1.20 and API 0.8. The control snapshot and its ordered events carry the
   runnable action list for the omni bar. All entry points use the daemon's Lua worker.
7. **Plugin CLI commands.** Built on daemon 1.20 and API 0.8.
8. **Decorations**. Built on daemon 1.20 and API 0.8. The shell draws badges, subtitles and statuses.
9. **`ui.banner`**, then `ui.pick` and `ui.input` once the omni bar exists.
10. **Generated reference docs.**
11. **The wake plugin** (`a_3B65QbqKN`).
12. **Helpers, stall notices, then group conversation policy** (`a_3B7OSzarP`).
    The `helpers` plugin judges helper notices and orphan timing on the helper's daemon.
    Rust supplies current facts and checks each action before it runs. A disabled or broken
    plugin leaves orphans open. Rust still marks them, makes them eligible for attention and
    reopens helpers with their maker. The `stalls` plugin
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
- **Replacing a banner's text.** A key with an unanswered banner refuses another (section 12.1).
- **Network, files and processes.** A plugin that needs them drives a pane.
- **Doorbell timings as settings.** They are mechanism (section 3.4).
- **Reopening helpers with their maker in Lua.** It stays in Rust (section 3.2).
- **Per-plugin budgets.**
- **Merging two users' pushed plugins on one daemon.** The last push wins.
