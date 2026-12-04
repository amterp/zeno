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
| `package-fetching-and-pinning` | One package manager fetches harness adapters, plugins and themes. This document says only where a package's plugins enter the runtime. |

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

`daemon/messages/stalls.rs`, with `long_blocks.rs`.

| | |
|---|---|
| **Reads** | For each member something waits on: what it is holding unread (`Service::holding`: the oldest message that would wake it, who wrote it, whether it was woken for it), its `Activity`, whether its doorbell can ring, whether a wake is pending, rung or left unsent, its pane's size and when it last drew, unread input, its maker, the group's home machine, and whether whoever waits is busy. Pane closes and who closed them. Whether the person can be reached. For long blocks: whether the pane is quiet or a helper. |
| **Triggered by** | Every doorbell pass, but it returns early until its own `due`. A handoff arriving. A pane closing. |
| **Times** | `STALL_AFTER` 2 min. `WORKED_AFTER` 15, so 30 min for "worked without a break" and for escalating to the person. `GONE_FOR` 1 h for a closed pane. A poll of a quarter of `STALL_AFTER`, clamped to 250 ms and 30 s. `LONG_BLOCK` 2 h. |
| **Remembers** | `Stalls` and an `Episode` per (member, group): the first unread message, since when, a `Stage` (`Watching`, `WokenAgain`, `Told`), what is pending for a busy recipient, whether it escalated. In memory, restarting from the daemon's start time. `stalls_told` and `block` cross a handoff. Pane-close records persist in the messaging store. |
| **Does** | Wakes the member once more (`Service::wake_again`, which rings through the doorbell). Tells whoever waits, as `@muster`, at the group's home. Escalates to the person. Records pane closes. Writes `msg.group.stalled`, `.moving`, `.untold_settled`. |
| **Safe because** | Only members that something waits on are judged, and Muster's own messages never count. Work restarts the clock. One wake, then one tell, per stall. It never tells the member itself, and leaves a blocked or stuck helper to the helper watch. A notice for a busy recipient is held, and dropped if the stall ends. Escalation needs a dialog or a covered prompt, a non-helper, no human among the authors, the person in reach, and 30 min. |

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
| Close a pane once it is at rest | action | H |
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
| Routing a post to the group's home machine. | When an orphan at rest is closed (`helper-idle-to-close` is level `none`). |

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
such as which posts are urgent and what a group's policy does. Those ports come after helpers and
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
    fn submit(&self, plugin: &PluginId, op: OpId, intent: Intent);
    /// Publishes a record, an event or a decoration. Returns the cap it broke, if it broke one.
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
    /// Writes every dirty store now. Called before a handoff and at stop.
    pub fn flush(&mut self);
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
            Ok(ToWorker::Stop) | Err(RecvTimeoutError::Disconnected) => return,
            Ok(message) => handle(&mut runtime, message),
            Err(RecvTimeoutError::Timeout) => {}
        }
        sleep = runtime.run_timers();
    }
}
```

`Shared` gains `plugins: Plugins`, a handle holding the sender and the `Wanted` set as an atomic
bitmask.

Two rules keep this from deadlocking, and both are checkable in review:

- **The worker holds no lock while Lua runs.** `Host::world` takes the session lock, copies, and
  releases. `Host::submit` only pushes onto a queue.
- **No thread waits on the worker while holding the session or messages lock.** A request that
  needs an answer from Lua (`RunAction`, `RunCommand`, `Ask`) returns a new `Handled::Plugin`
  variant from `Session::handle`, the way `Handled::Read` already lets go of the lock part way,
  and waits on the reply channel after the lock is released, for at most 30 s.

### 4.4 Where observations come from

`Session::emit` is where the daemon's model has accepted a change: it runs under the session lock
after the record is updated. We add one call there, after `tell_api`:

```rust
self.plugins.observe(&payload, &self.panes);
```

`observe` checks the `Wanted` bitmask first. With no listener for that kind it returns after one
atomic load, so a daemon with no plugins pays nothing per event. Otherwise it builds an owned
`Observation` (section 6.1) and pushes it with `try_send` on a bounded channel of 4096, the depth
`effects::Reports` uses. A full channel drops the observation and logs
`plugin.observations.dropped`, the same never-block rule the pane reader follows. Lua never runs
under the session lock and never on a pane's reader thread.

`emit` is called per accepted change, not per output chunk. The finest-grained thing a plugin can
observe is a change to a pane's record or facts. No primitive hands Lua pane output, and none will.

Messaging has its own lock and its own publish path. Posts, reads and a member starting or
stopping to hold unread messages are observed from there, at the point `delivering` in
`daemon/messages/mod.rs` has stored the message, under the same rule: build, `try_send`, return.

### 4.5 Where intents go

An intent is carried out on the worker thread, after the handler that asked for it has returned,
by taking the session lock and calling the same `Session::handle` a CLI request reaches. The
request carries a `Cause` naming the plugin, so the events it causes are attributed in the API and
the run log. `Cause` in `daemon/api/hub.rs` gains `plugin: Option<PluginId>`.

Every guard is checked inside `handle`, under the lock, against the state as it is then. Section
6.2 lists them.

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

`plugin.toml` is data, like a harness adapter's `manifest.toml`: `muster plugin list`, the version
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
    pub at_ms: u64,
    pub body: Value,          // the event's own fields, as below
}
```

| Kind | Subject | Fields | Sent when |
|---|---|---|---|
| `pane.opened` | pane | `pane` | A pane is made, restored, or first seen on a linked machine. |
| `pane.closed` | pane | `pane`, `reason`, `by` | `Session::forget`. The pane's store entries are kept until `pane.forgotten`. |
| `pane.forgotten` | pane | `pane` | A closed pane can no longer be reopened (`reopen_closed_minutes` ran out). Store entries, timers and records for it are dropped after delivery. |
| `pane.state` | pane | `from`, `to`, `source`, `since_ms` | The pane's state changed. `source` is `hook`, `screen`, `process` or `osc7501`. |
| `pane.facts` | pane | `changed` (the keys), `facts` | Any fact changed: `context_used`, `context_tokens`, `subagents`, `waiting`, `compacting`, `model`. |
| `pane.agent` | pane | `from`, `to` | An agent arrived in the pane or left it. |
| `pane.session` | pane | `from`, `to`, `change` | The session id changed, or the context was `cleared` or `compacted`. |
| `pane.turn` | pane | `serial`, `typed_by` | A turn began. `typed_by` is `someone`, `doorbell` or `chore`. |
| `pane.unread` | pane | `program`, `bytes` or nil | A program stopped reading its input, or started again. |
| `pane.wait` | pane | `reason`, `since_ms`, `ran_out` | A declared wait began, ended or ran out. |
| `pane.moved` | pane | `directory` | The working directory changed. |
| `pane.orphaned` | pane | `maker` | A helper's maker closed. |
| `msg.posted` | group | `group`, `seq`, `from`, `to`, `urgent`, `body` (first 4 KiB) | A message was stored. |
| `msg.read` | group | `group`, `by`, `through` | A member's read cursor moved. |
| `msg.holding` | group | `group`, `member`, `first`, `first_at_ms` or nil | A member began or stopped holding unread messages that would wake it. |
| `busy.changed` | none | `participant`, `busy` | An answer about a participant's busyness arrived or expired. |
| `person.reach` | none | `in_reach` | The person became reachable or unreachable. |
| `link.changed` | machine | `machine`, `up` | A link to another machine came up or went down. |
| `intent.done` | pane or none | `op`, `intent`, `outcome`, `reason` | An intent this plugin submitted finished (section 6.2). Delivered to that plugin only. |
| `timer` | pane or none | `key`, `data` | A durable timer is due. Delivered to its plugin only. |
| `banner.answered` | none | `key`, `picked`, `text` | The person answered a banner this plugin raised. Delivered to that plugin only. |
| `config.changed` | none | | The plugin's resolved settings changed. A reload follows unless the plugin registered for this. |
| `daemon.started` | none | `how` | Once, after load: `fresh`, `restored` (after a restart) or `handoff`. |
| `plugin.<id>.<name>` | none | the payload | Another plugin called `muster.emit`. |

**The status source.** `osc-7501-and-7577-adoption` requires every status event to say where the
state came from. Today the pane record has one boolean, `state_reported`. We add
`StateSource state_source` to `Pane` in `proto/muster_daemon.proto` and to `Pane` in
`proto/muster_api.proto`, set where `Session::apply_report` applies a `Reported::Agent`:

| Value | Set when |
|---|---|
| `hook` | The state is the agent's own report (`Publication.reported`), which arrived as `PaneRequest.Report`. |
| `screen` | The detector's manifest rules read it off the screen. |
| `process` | It follows from the process and not the screen: no agent in the pane, the agent's program exited, or the program stopped reading its input (`stuck`). |
| `osc7501` | An OSC 7501 sequence set it. Nothing emits this value until that ruling is built; the enum reserves it so that plugins written now handle it. |

`state_reported` stays, and equals `state_source == hook`. A plugin that acts on a state should
check the source when being wrong is costly: `screen` and `osc7501` are read from bytes a program
printed, and `hook` is not.

### 6.2 Intents

An intent is a request to change something. A handler's call returns an operation id at once and
never blocks. The daemon carries the intent out after the handler returns, checks its guards under
the session lock, and sends the plugin an `intent.done` with one of these outcomes:

| Outcome | Meaning |
|---|---|
| `done` | It happened. For typing, the agent took the line. |
| `refused` | A guard failed. `reason` names it: `no_pane`, `not_owned`, `no_agent`, `session_changed`, `pending`, `cannot`, `not_at_rest`, `rate_limited`, `disabled`. |
| `gave_up` | Typing was tried and the agent never took the line (`Compaction::given_up`). |
| `superseded` | A later request replaced it before it ran. |
| `lost` | The link to the machine that owns the pane dropped before an answer came. |

Every intent accepts `op`, a string the plugin chooses. Submitting an intent with the `op` of one
still in flight returns that operation and submits nothing, so a handler that runs twice asks once.

```rust
pub enum Intent {
    Compact { pane: PaneId, focus: Option<String>, then: Option<String>, guards: Guards },
    Clear { pane: PaneId, then: Option<String>, guards: Guards },
    TypeWhenReady { pane: PaneId, text: String, enter: bool, guards: Guards, give_up_after: Duration },
    Post { to: Recipient, body: String, urgent: bool, alone: bool, options: Vec<String> },
    TellPerson { body: String, about: Option<PaneId>, options: Vec<String>, key: Option<String> },
    WakeAgain { member: String, group: GroupId },
    Close { pane: PaneId, if_at_rest: bool },
}

pub struct Guards {
    /// Refuse unless the pane's agent is still in this session.
    pub expect_session: Option<String>,
    /// Refuse if the pane already has a compaction, a clear or a follow-up queued.
    pub unless_pending: bool,
}
```

| Intent | Rust carries it out with | Guards always applied |
|---|---|---|
| `Compact`, `Clear` | `Session::compact` and `Session::clear`, extended with `Guards` and an operation id. The typist does the typing. | The pane exists, this daemon owns it, an agent is in it, its harness can compact (`cannot` otherwise). |
| `TypeWhenReady` | A new `Line` implementation for the typist, typed as `Input::Chore`. | As above, plus one line per pane at a time: it waits behind a compaction or a rename. |
| `Post` | `Service::post_as_muster`, `tell_as_muster` or `tell_alone_as_muster` through `delivering`, or `notices::post_at_home` when the group's home is another machine. | The recipient exists. The message is attributed to `@muster` with the plugin's id recorded on it. |
| `TellPerson` | `notices::tell_the_person`. | The pane named in `about` is not quiet. |
| `WakeAgain` | `Service::wake_again`, then the ring. | The member holds something unread and its doorbell can ring. |
| `Close` | `Session::close_with_maker`, generalized: closes any pane this daemon owns. | With `if_at_rest`, the pane is idle with nothing unread, rechecked under the lock. |

`Compact` with `expect_session` and `unless_pending` is the conditional form of `pane.compact` that
section 1.1 says is missing. The same two fields are added to `CompactAgent` and `ClearAgent` in the
MIP-10 API and to `muster pane compact`, since a person's script has the same race a plugin has.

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
the outside world only through intents, and each intent is one of seven typed requests the daemon
checks. A plugin that needs to run a program types a command into a pane, where the person can
see it.

Lua bytecode is never loaded: `mlua` is set to accept text chunks only.

### 7.2 Budgets

| Limit | Default | When it is reached |
|---|---|---|
| Memory per plugin | 16 MiB | The allocation fails, the handler raises, and the plugin is stopped: a state that ran out of memory mid-update cannot be trusted. |
| Instructions per handler | 10 million | The handler is interrupted with an error. The state is intact and the plugin keeps running. |
| Instructions for `init.lua` | 50 million | The load fails. |
| Wall time per handler | 250 ms | Checked from the same hook, for a handler that spends its time inside a host function. Treated like the instruction limit. |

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
`Runtime::flush` saves immediately. A plugin cannot observe the difference: a read always sees the
last write.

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
  "records": [ ]
}
```

| Rule | |
|---|---|
| Size | 256 KiB per plugin, checked at `set`. Past it `set` raises. A key is at most 128 bytes. |
| A pane closes | Its entry moves from `panes` to `closed_panes`, so a pane reopened within the hour gets its state back. `pane.forgotten` deletes it. |
| A plugin is removed | Its file stays. `muster plugin forget <name>` deletes it. A plugin that comes back finds its state. |
| A file does not parse | It is renamed `<plugin>.json.corrupt-<seconds>`, as `persist::move_aside` does, the plugin starts empty, and `plugin.store.corrupt` is logged at warn. |
| A newer `version` | The plugin is not loaded, and the file is left alone. An older daemon must not rewrite a newer daemon's state. |
| A save fails | Logged as `plugin.store.write_failed` and retried at the next write. The plugin keeps running on memory. |

The format follows the state file's rule in `daemon/persist.rs`: a new field needs a default, a
field is never renamed, and anything else raises `version`.

### 8.2 Across a handoff

A daemon handing over calls `Runtime::flush`, then sends each plugin's state in the handoff's
`Session` frame (section 17.1). The successor calls `PluginStore::import` before it loads any
plugin. The files alone would usually be enough, since both daemons share a directory. We carry the
bytes anyway so that the successor never depends on a write having reached the disk, which is the
rule the rest of the handoff follows.

This replaces the four values the features carry by hand today: `Compaction.nudged`, `maker_told`,
`stalls_told` and `block`. Each port removes its own.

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
plugin's file, and when it is due the plugin receives a `timer` observation. A timer whose time
passed while the daemon was down fires once, at load. A timer scoped to a pane is dropped with the
pane's store entry. Scheduling a key that exists replaces it. A plugin may hold 1024 durable
timers.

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
outcome is `lost`.

**One owner per built-in plugin.** Each runs `local` listeners only, so exactly one daemon acts on
each subject:

| Plugin | Subject | Which daemon acts |
|---|---|---|
| `compaction` | A pane | The pane's own daemon. It needs nothing from elsewhere, so it keeps working with the laptop asleep. |
| `stalls` | A group | The group's home daemon. It reads members on other machines from the mirror, and a member whose machine is unreachable is itself something to tell whoever waits. |
| `helpers` | A helper pane | The helper's daemon, which is where `makers::look` runs today. It posts to a maker elsewhere through the message router, and asks whether that maker is busy through `Busy`. |
| `wake` | A pane | The pane's own daemon. `muster wake` run from another machine is carried to it as an action. |

This changes one thing from today: `stalls::look` runs on every daemon for the members it holds and
posts to the group's home. After the port only the home daemon judges. A group whose home is
unreachable gets no stall notices until it is back, which is also when a notice could next be
delivered.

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

1. Refuses the push if it breaks a cap: 1 MiB a file, 8 MiB in all, 64 plugins, 256 files a plugin.
2. Writes it to `~/.muster/daemon/<install>.plugins/code.placing/`, then renames it over
   `code/`. The layout is `code/<source>/<name>/...` with `code/manifest.json` listing every file's
   SHA-256, the settings, and which app pushed it.
3. Tells the worker to load. Plugins whose files and settings did not change are left running.
4. Answers with a `LoadReport` per plugin, which `muster reload` prints.

A daemon that starts with no window attached, after a reboot or on an SSH machine, loads the
built-in plugins and then whatever `code/` holds, with the settings stored beside it. That is how a
remote daemon keeps compacting with the laptop closed.

When two apps are attached to one daemon, the last push wins. `manifest.json` records which, and
`muster plugin status` says so. We do not merge two users' plugins.

The app pushes on config load, on `muster reload`, and when a watched plugin file changes. The
Swift `ConfigWatcher` gains `init.lua` and `~/.muster/plugins/`.

### 10.3 Version checks

Three versions are involved, and each answers a different question:

| Version | Today | Answers |
|---|---|---|
| Daemon protocol (`PROTOCOL`) | 1.20 | Can this app send `SetPlugins` to that daemon? It needs 1.21. |
| Plugin API (`PLUGIN_API`, new) | none; starts at 1 | Can this daemon run that plugin? |
| MIP-10 API (`API`) | 0.8 | Can that client read plugin records? It needs 0.9. |

**A daemon too old for plugins.** The client checks the daemon's protocol minor with `too_old`
before sending, as it does for every newer request, and reports "this machine's daemon is older
than plugins (1.21)" in `muster reload` and `muster window`. In practice an app upgrades an older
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

### 11.2 Reading

Every read inside one handler sees one snapshot, taken before the handler started.

| Call | Returns |
|---|---|
| `muster.panes([filter])` | Panes. `filter`: `owned`, `harness`, `state`, `directory` (a path prefix), `maker`, `helper`. |
| `muster.pane(ref)` | One pane by id or callsign, or nil. |
| `muster.groups()`, `muster.group(id)` | Groups: `id`, `name`, `home`, `owned`, `members` (each `name`, `pane`, `kind`). |
| `muster.holding([group])` | What members hold unread: `member`, `pane`, `group`, `first`, `first_at_ms`, `authors`, `woken`. |
| `muster.busy(participant)` | `"busy"`, `"free"` or `"unknown"`. Asking starts a question to the machine that knows; `busy.changed` follows. |
| `muster.person` | `in_reach` (boolean), `name`. |
| `muster.machine` | `id`, `name` of this daemon's machine. |
| `muster.now_ms()` | Wall time from the `Clock`. |
| `muster.config` | This plugin's settings at the root, read-only. |
| `muster.api_version` | The plugin API version. |
| `muster.plugin` | `name`, `version`, `source`. |

A pane has these fields, all read-only:

| Field | |
|---|---|
| `id`, `callsign`, `name`, `title`, `directory`, `machine`, `owned` | As on the pane's record. |
| `harness`, `session` | The agent's harness and session id, or nil. |
| `state`, `state_source`, `since_ms` | `"working"`, `"blocked"`, `"idle"`, `"waiting"`, `"stuck"`, `"done"`, `"unknown"`, `"unreachable"`. |
| `facts` | `context_used` (percent), `context_tokens`, `subagents`, `waiting`, `compacting`, `model`, `idle_since_ms`, `last_input_ms`. Each nil until the agent has said it. |
| `can` | `compact`, `clear`, `read_prompt`: what the harness's manifest allows. |
| `pending` | `"none"`, `"compaction"` or `"follow_up"`. |
| `turn` | `serial`, `typed_by`. |
| `unread` | `program`, `bytes`, or nil. |
| `maker`, `helpers`, `quiet`, `hidden` | |
| `last_post_ms`, `asked_since_post` | From the messaging service. |

`context_tokens`, `idle_since_ms` and the `events` stream are added by cards `a_3B65J1t32` and
`a_3B65JRAhI`. This document names them as the plugin sees them and leaves their wire shape to
those cards.

### 11.3 Acting

| Call | Intent |
|---|---|
| `pane:compact{ focus, then_prompt, expect_session, unless_pending, op }` | `Compact` |
| `pane:clear{ then_prompt, expect_session, unless_pending, op }` | `Clear` |
| `pane:type_when_ready(text, { enter, expect_session, give_up_after, op })` | `TypeWhenReady` |
| `pane:close{ if_at_rest, op }` | `Close` |
| `muster.post{ to, group, body, urgent, alone, options, op }` | `Post`. `to` is a pane or participant name. |
| `muster.tell_person{ body, about, options, key, op }` | `TellPerson` |
| `muster.wake_again{ member, group, op }` | `WakeAgain` |

Each returns the operation id. `then_prompt` is `then` in the request; `then` is a Lua keyword.

### 11.4 State, timers, publishing

| Call | |
|---|---|
| `muster.store`, `pane:store()` | Section 8.1. |
| `muster.after`, `muster.schedule`, `muster.unschedule`, `muster.scheduled` | Section 8.3. |
| `pane:config()` | This plugin's settings resolved for that pane (section 13). |
| `pane:decorate(key, spec)`, `pane:undecorate(key)` | Section 12.3. |
| `muster.set_record(ns, key, value, [opts])`, `pane:set_record(...)`, `muster.delete_record(ns, key)` | Section 14.3. |
| `muster.emit(name, payload)` | Section 14.3. |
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
local function reset(pane)
  local s = pane:store()
  s:set("crossed", false)
  s:set("nudged", false)
end

muster.on("pane.session", function(ev) reset(muster.pane(ev.pane)) end)
muster.on("pane.agent", function(ev) if not ev.to then reset(muster.pane(ev.pane)) end end)

muster.on("pane.facts", function(ev)
  local pane = muster.pane(ev.pane)
  local used = pane.facts.context_used
  if not used or pane.facts.compacting then return end
  local cfg, s = pane:config(), pane:store()

  local at = cfg.compact_at
  if at and used >= at then
    if not s:get("crossed") then
      s:set("crossed", true)
      pane:compact{ expect_session = pane.session, unless_pending = true, op = "threshold" }
    end
  elseif at then
    s:set("crossed", false)
  end

  local nudge = cfg.nudge_at
  local wanted = nudge and pane.can.compact and (not at or nudge < at) and pane.pending == "none"
  if wanted and used >= nudge then
    if not s:get("nudged") then
      s:set("nudged", true)
      muster.post{ to = pane.id, alone = true, op = "nudge", body = string.format(
        "Your context is %d%% full. Compact it yourself when you reach a good stopping point.",
        math.floor(used)) }
    end
  elseif nudge and used < nudge then
    s:set("nudged", false)
  end
end)

muster.on("intent.done", function(ev)
  if ev.op == "nudge" and ev.outcome ~= "done" then
    muster.pane(ev.pane):store():set("nudged", false)   -- try again at the next report
  end
end)
```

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
from `@muster`. We do not add a second kind of banner. The message records the plugin's id, and
`Banner` in `proto/muster.proto` gains `string via_plugin` so the shell can say which plugin spoke.
The answer comes back as `banner.answered` with the `key`.

Raising a banner with a `key` that is still unanswered replaces its text and raises nothing new. A
banner about a quiet pane is refused. A plugin may raise 6 banners a minute.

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

The daemon sends the window that started the action a `PluginPrompt` event, and the window answers
with `AnswerPluginPrompt` (section 17.1). The callback runs as a handler of its own, under its own
budget. A prompt is cancelled with `"timeout"` after 5 minutes, `"closed"` if the window goes away,
and `"replaced"` if the plugin opens another: one prompt per plugin at a time.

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
`[plugins.<name>]`, then the default in `plugin.toml`. This is `Placed::resolve` in
`muster-core/src/compaction.rs`, made generic over a key and a value, and it stays in Rust: it is
the rule `compaction-thresholds-scoping` records, applied to every plugin. `pane:config()` returns
the result, and `muster.config` the root table.

**A pane's own value.** `muster plugin set --pane otter compaction.compact_at 90` sets it, and
`--unset` removes it. The daemon keeps it on the pane's record for as long as the pane lasts, as it
keeps `own_compaction` today.

**Compaction's existing keys.** `compact_at` and `compact_nudge_at` at the root, in
`[harness.<name>]` and in `[[directory]]` are replaced by `plugins.compaction.compact_at` and
`plugins.compaction.nudge_at` in the same three places. Muster is before 1.0 and keeps no alias.
`muster pane compaction` stays as a core verb and becomes a short form of `muster plugin set`. This
revises `compaction-thresholds-scoping` (level `none`), and the compaction port records the
revision when it makes the change.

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

- **The omni bar**, which lists actions from every attached daemon by `title`.
- **A keybinding**: `[keymap]` binds a chord to `action:<plugin>.<name>`.
- **The CLI**: `muster action run wake.snooze [--pane otter] [minutes=20]`, and
  `muster action list`. It asks the daemon directly, so it works with no window.
- **The API**: `plugin.run_action` (section 17.2).

With `--pane` naming a pane on another machine, the action runs on that pane's daemon, carried
over the link. An action returns `{ text, json, exit }` or a string, or raises. It has the handler
budget of section 7.2, so an action that needs longer starts the work and returns.

The omni bar also runs Muster's own built-in actions, which live in the app. `muster action list`
shows those under `core.` when a window is attached. That half belongs to the omni bar card.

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
returns what an action returns.

**How the CLI finds it.** `What` in `crates/muster-cli/src/args.rs` gains a variant marked
`#[command(external_subcommand)]`, which clap matches only when no core verb matched. Core verbs
therefore win by construction, as `lua-ui-and-cli-surfaces` requires, and a plugin that registers
`pane` is reported in `muster plugin status` as shadowed and never reached. Registering any name
from the ruling's list, or any other verb `What` holds, is that case.

The CLI sends the raw arguments, its working directory and `$MUSTER_PANE` to the daemon named by
the pane's `$MUSTER_DAEMON`, or this machine's daemon outside a pane, as `RunPluginCommand`
(section 17.1). The daemon parses them against the spec and runs the handler. Parsing in the
daemon means one parser, and a CLI older than a plugin still runs it. The answer is text for
stdout, text for stderr and an exit status, at most 1 MiB.

**Help with no daemon.** The CLI caches every daemon's command specs at
`~/.muster/state/plugin-commands.json` each time it talks to one. `muster wake --help`,
`muster --help` and `muster completions` read the cache when no daemon answers and say the list
may be stale. Running a command needs the daemon.

Two plugins that register one name: the later in layering order wins, and the other is reported.

### 14.3 Records and events on the daemon API

```lua
muster.set_record("wake", "next", { at_ms = t, prompt = p }, { persist = true })
pane:set_record("wake", "pending", { count = 2 })
muster.delete_record("wake", "next")
muster.emit("fired", { pane = pane.id })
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
| All of a plugin's records | 1 MiB |
| Record writes per plugin | 20 a second, burst 40 |
| An event's payload | 16 KiB |
| Events per plugin | 20 a second, burst 40 |

Past a cap the call returns `nil, reason` and the daemon logs `plugin.rate_limited` at most once a
minute per plugin.

`persist = true` keeps the record in the plugin's store file, and it is published again at load
before `init.lua` runs. Other records end when the plugin unloads. A pane's records end with the
pane.

`muster.emit` is fire and forget: subscribers on `PLUGINS` receive it, other plugins receive it as
`plugin.<id>.<name>`, and nobody who was not connected ever sees it. `muster events --json` (card
`a_3B65JRAhI`) prints both records and events.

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
| `t.pane{...}`, `t.group{...}`, `t.close(pane)` | Build the world. Each change delivers the observation a daemon would. |
| `t.state(pane, to, source)`, `t.facts(pane, {...})`, `t.emit(kind, body)` | Deliver observations. |
| `t.advance(duration)` | Move the clock and run every timer that comes due. |
| `t.config{...}`, `t.pane_config(pane, {...})` | Set the plugin's settings. |
| `t.expect_intent{...}`, `t.expect_no_intent()`, `t.intents()` | Assert on what the plugin asked for since the last assertion. |
| `t.finish(op, outcome, [reason])` | Answer an intent, delivering `intent.done`. |
| `t.posted()`, `t.records()`, `t.decorations(pane)`, `t.logged()` | Read what the plugin published. |
| `t.restart()` | Unload and load again with the same store and clock, as a daemon restart does. |
| `t.run_action(name, args)`, `t.run_command(argv)` | Invoke as a person would. |

The command prints one line per case, exits 1 on a failure, and takes `--json`. The same runner is
a library, `muster_lua::testing`, so a Rust test in `crates/muster-lua` runs every built-in
plugin's `tests/` in the gate.

### 15.3 How a port keeps its feature's tests

`lua-agent-plugins` says a port never weakens tests. Each feature has two kinds today, and each has
a home after the port:

| Today | After the port |
|---|---|
| Unit tests that call a pure `judge` with explicit times: `makers.rs`, `stalls.rs`, `compaction.rs`. | The same cases as `tests/*.lua` for the plugin, driving the fake clock. Each Rust case that is removed names the Lua case that replaced it in the port's commit. |
| Integration tests against a real daemon and a fake agent: `tests/daemon/compactions.rs`, `doorbell.rs`. | Unchanged in what they assert. They run against the daemon with its built-in plugins loaded, which is the default. Timings they shrank through `MUSTER_DAEMON_*_MS` are pushed as plugin settings: `muster_harness::Daemon` gains `start_with_plugin_settings`. |
| The `--claude-code` and `--codex` tiers compacting through the daemon. | Unchanged. |

New with the runtime: a daemon integration test per primitive (an observation reaches a listener,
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

### 17.1 Daemon protocol, 1.21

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

message RunPluginAction { string action = 1; string args_json = 2; optional string pane = 3; }
message RunPluginCommand {
  repeated string argv = 1; string cwd = 2; optional string pane = 3; bool json = 4;
}
message PluginOutcome { string stdout = 1; string stderr = 2; int32 exit = 3; string json = 4; }
message PluginCommands { repeated PluginCommandSpec commands = 1; }   // the spec, as JSON per command
message PluginActions { repeated PluginActionSpec actions = 1; }

message SetPanePluginSetting {
  string pane = 1; string plugin = 2; string key = 3; optional string value_json = 4;
}
message AnswerPluginPrompt { uint64 prompt = 1; oneof answer { string picked = 2; string text = 3; string cancelled = 4; } }

// Event
message PluginPrompt {
  uint64 prompt = 1; string plugin = 2; PluginPromptKind kind = 3; string title = 4;
  repeated PluginPromptItem items = 5; string placeholder = 6;
}

// Pane
StateSource state_source = <n>;                 // HOOK, SCREEN, PROCESS, OSC7501
repeated Decoration decorations = <n>;
map<string, string> plugin_settings = <n>;      // "<plugin>.<key>" to a JSON value; the pane's own

message Decoration {
  string plugin = 1; string key = 2; DecorationKind kind = 3;   // BADGE, SUBTITLE, STATUS
  string text = 4; Tone tone = 5; optional uint32 progress_percent = 6;
}

// Handoff.Session
repeated PluginState plugin_states = <n>;
message PluginState { string plugin = 1; bytes json = 2; }

// PaneRequest.Compact and .Clear
optional string expect_session = <n>;
bool unless_pending = <n>;
optional string operation = <n>;
```

`version.rs` in `muster-daemon-proto` gains `pub const PLUGINS: u32 = 21;`, and the client refuses
each of these locally against an older daemon through `too_old`. `PeerFrame` needs nothing new: an
intent or an action for a pane elsewhere travels as an API request over `ApiFrame`.

### 17.2 MIP-10 API, 0.9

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
message PluginEvent { Source source = 1; string plugin = 2; string name = 3; string json = 4; uint64 at_ms = 5; }

// Requests
message RunPluginAction { string action = 1; string args_json = 2; optional string pane = 3; }
// answered with: bool ok, string text, string json, string error

// Pane
StateSource state_source = <n>;
repeated Decoration decorations = <n>;

// CompactAgent and ClearAgent
optional string expect_session = <n>; bool unless_pending = <n>;
```

`Features` lists `plugin.run_action` under `requests` and `PLUGINS` under `topics`, so a client
asks before it relies on either.

### 17.3 The shell seam (`proto/muster.proto`)

`RosterPane` and `PaneStateChanged` gain `repeated Decoration decorations`. `Banner` gains
`string via_plugin`. Two messages carry a prompt to the omni bar and its answer back, shaped as
`PluginPrompt` and `AnswerPluginPrompt` above. A request carries `RunAction { action, args_json,
pane }` from the omni bar or a keybinding.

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
| `plugin.intent.done` | info | `intent`, `op`, `outcome`, `reason`, `took_ms` |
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
2. **The daemon hosts it.** The worker, observations from `Session::emit` and messaging, the pane
   and messaging facts, `state_source`, the file-backed store and its handoff, built-in plugins in
   the data directory, `muster plugin list`, `status`, `disable`, the run log events. Protocol 1.21.
3. **Intents.** `Compact`, `Clear` and their guards on the request and the API, `Post`,
   `TellPerson`, `WakeAgain`, `Close`, `TypeWhenReady`, `intent.done`.
4. **Settings and pushed code.** `[plugins]`, `[lua]`, scoped resolution, `SetPlugins`, the cache,
   `init.lua`, reload, `muster plugin set`, the version checks.
5. **The compaction port** (`a_3B7OSXCYB`). Needs 1 to 4 and the pane facts card.
6. **Records, events and actions on the API** (`a_3B7OTP69P`), with `muster action`.
7. **Plugin CLI commands.**
8. **Decorations**: daemon, API, seam, then the shell.
9. **`ui.banner`**, then `ui.pick` and `ui.input` once the omni bar exists.
10. **Generated reference docs.**
11. **The wake plugin** (`a_3B65QbqKN`), then helpers and stalls (`a_3B7OSzarP`), one at a time.

Steps 6 to 10 do not depend on each other.

### 20.2 Left out of v1

- **A handler that waits.** Handlers run to completion and learn outcomes from later observations.
  Coroutine-style `await` over intents would read better and makes budgets, reload and tests
  harder. We add it when a plugin's code shows the need.
- **Plugins calling plugins.** They share events and actions only.
- **Network, files and processes.** A plugin that needs them drives a pane.
- **Doorbell timings as settings.** They are mechanism (section 3.4).
- **Reopening helpers with their maker in Lua.** It stays in Rust (section 3.2).
- **Per-plugin budgets.**
- **Merging two users' pushed plugins on one daemon.** The last push wins.
