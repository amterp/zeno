# Lua plugins

Each daemon runs the built-in plugins in its data directory, in `plugins/<name>/`.

- `compaction` compacts an agent past `compact_at` and reminds it past `nudge_at`, its settings
  in `[plugins.compaction]` (`muster docs agents`).
- `conversation` sets the delivery new groups start with from `delivery` in
  `[plugins.conversation]`, `now` or `when_idle`. Left unset, groups start with the daemon's
  fallback. An explicit policy file takes precedence, and a running plugin can supply its own
  general or named defaults with `muster.group_defaults` (section 11.8 of `docs/lua-plugins.md`).
- `helpers` tells a maker when its helper needs attention and closes orphaned helpers at rest.
  A disabled or failed plugin leaves orphaned helpers open.
- `stalls` checks when a group is held up on a member and tells the person about long dialogs.
  `muster docs configuration` lists its timing settings.
- `wake` schedules prompts through `muster wake`.

Your own plugins are the `init.lua` beside `config.toml`, which is the plugin named `user` and can
`require` any other `.lua` file beside it by its name (`require("helpers")` for `helpers.lua`), and
each directory with a `plugin.toml` in the `plugins/` beside it, which replaces a built-in plugin of
the same name. The plugins of the packages you installed (`muster docs packages`) are sent too, and
a local plugin of the same name replaces one. Muster sends them, with the `[plugins]` settings, to
every daemon it attaches whenever it reads `config.toml`, and again when one of them is saved
(`muster docs configuration`); a daemon keeps what it was sent last and runs it after a restart too.
A plugin can listen, read panes and groups, keep a store and run timers, and ask the daemon to
compact or clear a pane, type a line at an idle agent, close an orphaned helper, or post as Muster,
and it hears how each try ended in `intent.ended`. Each of those calls takes an `operation`, the
plugin's own name for the work, and returns a table: the `operation`, the `intent`, the `pane`, and
the try's number as `submission`. A call the daemon refused outright has no `submission`, and has
`outcome = "refused"` and a `reason` instead. A call whose operation is still in flight returns that
try's `submission` and asks for nothing again. What it asks about a pane on another machine is
carried to that machine's daemon, which checks its guards there.
`docs/contracts.md` in the repository is the design the Lua API is being changed to, and
`docs/lua-plugins.md` the design of the runtime underneath it.

    muster plugin list
    muster plugin status compaction
    muster plugin disable compaction
    muster plugin check ~/.muster/plugins/standup
    muster plugin test ~/.muster/plugins/standup --json

## What the daemons run

These ask every daemon the window is attached to, so a laptop and a devenv answer together;
with no window, this machine's daemon answers. Each takes `--json`, which prints `plugins`, one
entry per plugin with the `machine` and `daemon` it is on, and `failed`, the daemons that could
not answer.

| Command | |
|---|---|
| `muster plugin list` | Each plugin's version, source (a package plugin's names its package and commit) and health: `running`, `degraded` (a handler was stopped), `stopped` (for memory), `failed`, `not loaded`, `disabled` or `shadowed`. |
| `muster plugin status [name]` | The same, with counts of listeners, timers, actions and commands, memory, store size, the operations it remembers, and each stopped handler with its last error. With no name it starts with who pushed the plugins each daemon runs, such as `Muster 0.31.0 on studio`, and `--json` gives that as `pushes`. |
| `muster plugin disable <name>` | Turns a plugin off until its daemon restarts. Its store is saved and kept. |
| `muster plugin disable --all-user` | Turns off every plugin that is not built in, and every one loaded later, for a broken `init.lua`. Built-in plugins keep running. |
| `muster plugin enable <name>` | Turns a disabled plugin back on and loads it. |
| `muster plugin forget <name>` | Deletes the store of a plugin the daemon no longer has. Refused while it has it. |

## A pane's own settings

`muster plugin set` gives one pane a plugin setting of its own, which beats every place in
`config.toml` for that pane. The pane's daemon keeps it for as long as the pane lasts, across a
restart, a handoff and a reopen. `--pane` names the pane; without it, the pane the command runs
in.

    muster plugin set --pane otter compaction.compact_at 90
    muster plugin set tidy.after 10m
    muster plugin set --pane otter compaction.nudge_at --unset

The value is sent as JSON when it reads as JSON (`90`, `true`, `"two words"`), and as the word
itself otherwise (`none`, `10m`). The daemon checks it against the plugin's `plugin.toml` and
refuses a key the plugin does not declare, a setting declared `scope = "root"` (naming the root key
`[plugins.<name>] <key>`), a value of the wrong type, and a plugin it does not run. `--unset` takes
the pane's value away, so `config.toml` decides again.

A plugin's store is `~/.muster/daemon/<install>.plugins/state/<plugin>.json`, saved within a
second of a write and whenever its daemon stops. A daemon handing its panes to a newer one hands
over each plugin's state as held in memory, so nothing waits on a save.

## Actions and publications

Use `muster action list` to list every core (`core.<binding>`) and plugin (`<plugin>.<id>`) action
from the open window's shared catalog, falling back to this machine's daemon when no window is
open. Run one by its qualified ID, with `--pane` for a target pane, `--daemon` for a specific
daemon, and arguments in `name=value` form:

    muster action list
    muster action run core.split_right --pane otter
    muster action run standup.snooze --pane otter minutes=20

Actions that require a window's menus or an open window are marked `needs_window` in `--json` and
refused with `needs_window` when no window can run them. A plugin action registered with
`interactive = true` in its spec, because its handler asks the person, needs a window too: it runs
from the omni bar or a key, and is refused `needs_window` when the CLI, the API or another plugin
asks for it.

A handler's `ctx` holds `args`, `pane` (the record of the pane acted on), `caller_pane` (the record
of the pane the caller sits in, when it has one and this machine can see it), `interactive` (true
only for a person at a window), and `caller`: `omni`, `key`, `cli`, `api` or `plugin`. An action
for a pane on another machine runs on that machine's daemon with the same `caller`, `caller_pane`
and `interactive`.

The CLI interprets each value using the plugin's declared argument type and returns the action's
exit status. With `--json`, the run prints `stdout`, `stderr`, `exit`, and the plugin's optional
`json` result. The same action can run from the omni bar, a keybinding, or the daemon API. If the CLI reports
an unknown outcome, the invocation may already have run.

`muster events --json` prints the daemon's current plugin records in its first snapshot, then
record changes and custom events. A plugin can keep a record through a restart or handoff by
setting it with `durable = true`. Each record or event contains its `value` as JSON. Use
`muster.array{}` for an empty list and `muster.null` for a null inside a value. Custom events go to
current subscribers.

## Scheduled wakes

`muster wake --in 20m --prompt 'Check the build'` schedules a prompt for the pane you are in.
Use `--pane otter` to name a pane. Use `--at 17:15` for the next time the pane's daemon reads that
local time. The command prints the resolved date and UTC offset. `--same-session` keeps the wake
with the current harness session. By default the wake follows the pane through a harness restart.

`muster wake list` lists pending wakes on the daemon this command reaches. Add `--pane otter` to
select a pane and its owning daemon. `muster wake cancel <id>` removes a pending wake. Pass the
same `--pane` when cancelling a wake from a different machine. Once the prompt begins delivery,
cancellation can race with the agent receiving it.

Muster saves a wake before confirming the schedule. The sidebar and `muster window` show when
the next wake is due or waiting. A due wake waits for an idle, empty agent prompt. If the daemon
restarts with a wake in flight, it may deliver the line again when it cannot recover the outcome.

## Checking and testing a plugin

`muster plugin check` and `muster plugin test` run a plugin's code on this machine, in the
runtime a daemon loads it into, with no daemon and no window.

## What a plugin is

A directory:

    standup/
      plugin.toml      what it is, read without running any code
      init.lua         runs once at load; registers listeners, timers, actions, commands
      lib/*.lua        optional; reached with require("lib.name")
      tests/*.lua      optional; run by `muster plugin test`

```toml
name = "standup"     # lowercase letters, digits and `_`; the plugin's id everywhere
version = "1.0.0"
api = "0.2"          # the lowest plugin API version it runs on
summary = "Tells the person about a pane that has stayed blocked."
impact = "Blocked panes are not brought to you"   # what is lost while it is broken

[settings]           # the settings it reads, each with a type
nudge_after = { type = "duration", default = "5m" }
quiet_hours = { type = "bool", optional = true }
```

A setting's `type` is `string`, `int`, `number`, `bool`, `duration`, `percent` or `enum`, and
an `enum` lists its `values`. A setting needs a `default` unless it is `optional`. A setting read
only from `muster.config` rather than `pane:config()` may declare `scope = "root"` (the default is
`"pane"`), which refuses per-harness, per-directory, and per-pane placement. Both commands also take
a lone `init.lua`, or a directory with no `plugin.toml`, and read it as the `user` plugin, which
declares no settings.

Muster serves plugin API `0.2`. A plugin that declares an older or newer version reports
`needs_api`. Lua reads the running version as the string `muster.api_version`.

## `muster plugin check`

It compiles every `.lua` file, runs `init.lua`, and lists what the plugin registered with the
file and line of each:

    standup 1.0.0
      listeners: 2
        on("pane.state") at init.lua:4
        on("timer") at init.lua:17
      timers: 0
      actions: 1
        standup.snooze at init.lua:25
      commands: 0
    ok

It exits 0 when the plugin loads and 1 when it does not, with an `error:` line for each problem:
a syntax error in any file, an error `init.lua` raised, a `plugin.toml` key that is wrong.
`init.lua` runs against a daemon that refuses everything, so a plugin that acts while loading
gets an intent that ended `refused` with `queue_full` back from the call and nothing happens.

## `muster plugin test`

It runs each `tests/*.lua` file. Every `t.case` in a file gets the plugin loaded fresh, an empty
store, and a clock that starts at 2026-01-01 00:00:00 UTC and moves only when the test moves it.
Nothing sleeps, and nothing reaches the network or the disk.

```lua
local t = require("muster.test")

t.case("a pane blocked for five minutes is brought to the person", function()
  local otter = t.pane{ callsign = "otter" }
  t.state(otter, "blocked")
  t.advance("299s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{ intent = "tell_person", about = otter }
end)
```

It prints one line per case and exits 1 if a case failed, a file raised an error outside a
case, or no case ran:

    ok    tests/nudge.lua: a pane blocked for five minutes is brought to the person
    FAIL  tests/nudge.lua: the wait is a setting
          tests/nudge.lua:14: expected the intent {"intent":"tell_person"}, and the plugin asked for nothing
    1 passed, 1 failed

With `--json` it prints one document: `plugin`, `ok`, `passed`, `failed`, and `files`, each with
its `cases` (`name`, `ok`, `error`, and `output`, the lines the case printed).

### The test library

Every call below except `t.case` and `t.eq` belongs inside a case. A call that changes the
world also delivers the events a daemon would send for that change, so what the plugin reads
and what it was told cannot disagree.

| Call | |
|---|---|
| `t.case(name, fn)` | One test. It fails if `fn` raises. |
| `t.eq(got, want, [what])` | Fails unless the two are equal, tables compared by content. |
| `t.pane{...}` | Opens a pane and returns it. Any field a plugin reads on a pane can be given; `id` and `callsign` are made up when left out. `t.pane{ machine = "devenv", owned = false }` is a pane on another machine. Giving a closed pane's `id` reopens it. |
| `t.group{...}` | Makes a group. `members` may be pane callsigns. |
| `t.group_default([name])` | Returns the policy a new group of that name, or with no name, would start with: the daemon's fallback with the plugin's declaration laid over it. |
| `t.close(pane)`, `t.forget(pane)` | Close a pane, and end the time in which it can be reopened. |
| `t.state(pane, to, [source])` | Change a pane's state. `source` defaults to `hook`. |
| `t.facts(pane, {...})` | An agent's report: `context_used`, `model` and so on. |
| `t.session(pane, id, [change])` | A new session id, or the same one `cleared` or `compacted`. |
| `t.turn(pane, {...})` | A turn began. `typed_by` is `someone`, `doorbell` or `chore`. |
| `t.orphan(pane, maker)` | A helper's maker closed. `nil` for the maker undoes it. |
| `t.post{ group, author, to, body, delivery, override }` | Store a post. `delivery` is `now` or `when_idle`. Returns the entry number. |
| `t.read(member, group, through)` | A member read up to a message. |
| `t.holding(member, group, {...})` | What a member holds unread. `nil` in place of the table means nothing. |
| `t.busy(participant, answer)` | `busy`, `free` or `unknown`. |
| `t.reach(in_reach)` | Whether the person can be reached. |
| `t.link(machine, up)` | Take the link to a machine down or bring it up. While it is down that machine's panes read `unreachable`, and a try for one waits unsent, until the link is back or its deadline ends it `gave_up` with `unreachable`. |
| `t.emit(name, value)` | Another plugin's event, named `plugin.<id>.<namespace>.<name>`. |
| `t.drop_observations(n)` | Lose the next `n` events, then deliver `resync`. |
| `t.advance(duration)` | Move the clock, running each timer when it comes due and ending each try whose deadline passes. |
| `t.config{...}`, `t.pane_config(pane, {...})` | Set the plugin's settings, for every pane or for one. |
| `t.expect_intent{...}` | The next thing the plugin asked for must have these fields. Returns all of its fields. |
| `t.expect_no_intent()` | The plugin asked for nothing and cancelled nothing since the last assertion. |
| `t.expect_cancel(operation)` | The next operation the plugin cancelled must be this one. `t.cancels()` returns every one since the last assertion. A `forget` of an operation in flight counts as a cancel, and a cancel of one with nothing in flight is not counted. |
| `t.intents()` | Everything it asked for since the last assertion, which counts as asserting on it. |
| `t.finish(which, outcome, [why])` | End a try, which delivers `intent.ended`. `which` is an operation's name, a `submission` number, or the table `t.expect_intent` returned. `why` is a reason, or a table of `reason`, `guard` and `step`: `t.finish(asked, "refused", { guard = "session" })`. A try that was never sent, because its machine's link is down, cannot be finished. |
| `t.posted()`, `t.records()`, `t.decorations(pane)`, `t.emitted()`, `t.logged()` | What the plugin posted, published, drew, emitted and logged. |
| `t.restart()` | Load the plugin again over the same store and clock, as a daemon restart does, raising each pane's `context_generation` once. |
| `t.reload()` | Load the plugin again in the same daemon, as `muster plugin reload` does: its store and what is in flight stay, and its listeners, watches and timers start over. |
| `t.refuse(reason)` | Have the daemon refuse each call that would begin a try, with a reason such as `"queue_full"` or `"rate_limited"`. `t.refuse(nil)` ends it. |
| `t.calls()` | How many calls that act reached the daemon, whatever it answered. A call the runtime answered from what it remembers is not counted. |
| `t.handoff()`, `t.handoff_refused()` | Hand the plugin's state to a newer daemon, or have that refused. |
| `t.run_action(name, [args], [{ pane }])` | Run an action. Returns `stdout`, `stderr`, `exit` and `json`. |
| `t.run_command(argv, [{ pane, cwd }])` | Run a command as typed after `muster`: a string, or a list of words. |
| `t.fail_saves(failing)` | Make saving the store fail, as a full disk does. |
| `t.now_ms()` | The fake clock's time. |

An intent is matched by the fields the plugin's call was given, plus `intent`, the call's name
(`compact`, `clear`, `type_when_ready`, `close_orphan`, `tell_maker`, `post`, `tell_person`,
`wake_again`), `operation`, and `submission`. Where a field is a pane, pass the pane `t.pane`
returned.

The test host keeps the rule for a repeated operation that a daemon keeps, described under "What an
intent comes to". A cancel is recorded and ends nothing by itself in a test: to say the daemon took
the work back, finish the try with `"cancelled"`.

A test file may `require` the plugin's own modules, such as `require("lib.thresholds")`, to
test a function directly. It gets its own copy: the plugin under test is loaded separately for
each case.

## What a plugin runs under

These hold in a daemon as they do under both commands.

- A plugin has Lua 5.4's `string`, `table`, `math`, `utf8` and `coroutine` libraries, and
  `os.time`, `os.date`, `os.clock` and `os.difftime`. It has no `io`, `debug` or `package`, no
  `load`, `dofile` or `loadfile`, and `require` reaches only its own files.
- A handler may run 10 million instructions and for 250 ms, and `init.lua` 50 million
  instructions. Past that it is interrupted, and `pcall` does not catch the interruption.
- A plugin's state may hold 16 MiB. One that asks for more is stopped until it is reloaded.
- A handler that fails 5 times in a row, or 10 times in 10 minutes, is no longer run until the
  plugin is reloaded. The plugin's other handlers carry on.
- A plugin's store holds 256 KiB.

## What an intent comes to

Every intent takes four options besides its own:

- `operation` names the work, and the name is the plugin's alone across every pane. A call that
  leaves it out gets a random name no other call has.
- `expect` is a table of what must still be true of the pane when the daemon acts: `session`,
  `harness`, `maker`, `state`, `compacting_itself`, `context_generation`, an episode (`turn`,
  `work`, `rest`, `block`, `wait`, `unread_input`, `orphan`) and `holding`. A value is what the
  field must be, and `false` means it must be absent. An episode is `false`, its `number`, or a
  table of its `number` and other fields; `since_ms` is never compared, and a table that names it
  fails. `holding` is a holding from `muster.holding()`. `pane:expect("session", "rest")` returns
  that table for the named fields as the pane is now.
- `unless` is a list of `"pending"`, `"out_of_reach"` and `"holding"`: do nothing while a
  compaction is pending for the pane, while whoever is told cannot be reached, or while the pane
  holds a message unread.
- `give_up_after`, a duration such as `"10m"`, or `give_up_at_ms`, says when a try that has not
  ended is given up. It is 10 minutes when left out.

Not every intent takes every guard, and a guard an intent does not take is an error at the call,
as a misspelled option is. So are the options these replaced, such as `op` and `expect_session`.

`intent.ended` comes once for each try, carrying `operation`, `submission`, `intent`, `pane`,
`outcome`, `step`, `attempt`, and `reason`, `guard`, `already`, `retry_at_ms` and `data` when they
apply. The outcomes are `done`,
`refused`, `gave_up`, `cancelled`, `superseded` and `unknown`. `done` means the agent took the
line; for a post, that it was stored in its group and rung; for `wake_again`, that the wake was
queued to ring; and for `close_orphan`, that the pane closed. A guard that failed ends the try
`refused` with `reason = "guard"` and `guard` naming the field or the `unless` word. A compaction or
clear with `then_prompt` ends once: `step` is `line` when it ended before its follow-up was typed
and `then` when it ended after.

What a call does when its operation was called before depends on how that try ended:

| The earlier try | The call |
|---|---|
| is still in flight | returns that try's `submission` and asks for nothing |
| ended `done` | returns it as ended, with `already = true`, and asks for nothing |
| ended `unknown` with `interrupted`, or at step `then` | returns it as ended: the work may have happened, and the daemon will not do it twice |
| ended `refused`, `gave_up`, `cancelled` or `superseded` at step `line`, or `unknown` with `no_answer` | returns it as ended, with `retry_at_ms`, until that time; from then on begins the next try, with a new `submission` |
| was for other work, such as another pane | returns `refused` with `operation_reused` |

The runtime keeps the wait between tries, so a plugin may call on every event and in a loop. The
wait is 5 seconds after the first ending that did nothing and doubles for each one in a row, up to
5 minutes; `done` starts it over. A call changes it for its own operation:

- `retry_after = "1m"` waits that long after every ending, and `"0s"` not at all.
- `retry_after = false` asks for no repeat: the ending is returned for as long as it is remembered.
- `retry_at_ms` names the earliest time the next try may begin.

Two endings ignore what the call asked: a `cancelled` try may be repeated at once, and one refused
with `rate_limited` waits a minute. A call the daemon refused outright, with `queue_full` for one,
has no `submission` and is paced the same way, so a loop over it reaches the daemon once in each
wait.

The intent a call returns, and `intent.ended`, carry `attempt`: how many tries in a row ended
without `done` for a reason other than a guard. `data = { ... }` on a call, at most 4096 bytes as
JSON, comes back in both.

`pane:intent(operation)` and `muster.intent(operation)` return what is remembered of an operation,
or nil. `pane:forget(operation)` and `muster.forget(operation)` cancel it and free its name, so the
next call under the name acts again.

The runtime remembers at most 64 operations for a pane and 2048 for a plugin, and drops the oldest
ended one past either. An ending is also dropped a day after it, once its pane is forgotten. A call
under a dropped name asks the daemon again. `muster plugin status` says how many are remembered and
how many were dropped for room. A reload, a restart and a handoff keep what is remembered, and a
try that ended meanwhile is read back from the daemon at the load with no `intent.ended`. A call
with no `operation` is forgotten when it ends.

When a plugin is turned off for a pane, what it has in flight there is cancelled.

So a plugin that wants something done once for each occasion puts the occasion in the name, as
`"threshold:" .. pane.id .. ":" .. crossing`, and a plugin that wants it done at least once calls
again under a new name after `interrupted`.

A try for another machine is sent again by the daemon when the link returns, and the plugin does
nothing. A try nobody answered by its deadline ends `unknown` with `no_answer`, and one that was
never sent ends `gave_up` with `unreachable`.

`pane:cancel(operation)` and `muster.cancel(operation)` take back an operation's queued work and
return nothing. A cancel is not an intent: if it stops the try, that try ends `cancelled`.

A guarded post is checked just before it is stored or sent to its group's home, and a context that
changes after that is not caught.

`pane.facts` comes when a report changes the facts, not for every report. `resync` comes after
events were dropped: what `muster.panes()`, `muster.groups()` and `muster.holding()` return is
current, but a dropped `msg.posted` and its body are gone.

A pane's `last_input_at_ms` is the time it last accepted input, including a doorbell wake. Lua reads
the current value for a pane on its own daemon and the last published value for a linked pane.
Typing alone does not send a pane event.

Not built yet: plugin UI (`ui.banner`, `ui.pick`, `ui.input`). A post naming no group, or a guarded
post, to a pane on another machine ends `refused` with `unreachable`.

## Watches

A watch is a function the runtime runs again whenever what it reads may have changed, so a plugin
states what should be so for a pane and leaves the timing to the runtime:

    muster.watch_panes({ "pane.facts" }, { harness = "claude" }, function(pane)
      if (pane.facts.context_used or 0) >= 80 then
        pane:compact{ operation = "threshold:" .. pane.context_generation }
      end
    end)

`muster.watch_panes(kinds, filter, fn)` runs `fn(pane)` once for each pane the filter matches:

- when the plugin loads, and when a pane opens, reopens or starts to match;
- when an event of one of `kinds` is about the pane, or about a group it is in;
- after `resync`, `config.changed`, `daemon.started`, and a machine's link coming up;
- when an intent that run called ends, and again at that intent's `retry_at_ms`;
- when the run asked for it with `muster.again`, or the plugin calls `watch:run(pane)` on what
  `muster.watch_panes` returned.

The filter takes what `muster.panes` takes: `owned`, `harness`, `state`, `kind`, `directory`,
`maker` and `helper`. `muster.watch(kinds, fn)` is the same for no pane: `fn()` runs once each
time, and `watch:run()` takes no pane.

Several changes that arrive together lead to one run. Listeners run first, then watches: plugins
in the order they layer, a plugin's watches in the order it registered them, and panes by id. A
watch is not run for a pane the plugin is turned off for. Watches are registered in `init.lua`,
count with listeners toward the limit of 256, and are stopped by the circuit breaker as a listener
is.

`muster.again`, called inside a run, asks for one more run of that watch for that pane:

| Call | The run comes |
|---|---|
| `muster.again{ after = "30s" }` or `{ at_ms = ... }` | at that time; of several, the earliest |
| `muster.again{ pane = other }` | when anything about that pane changes, or its machine's link does |
| `muster.again{ panes = { maker = pane.id } }` | when a pane the filter matches changes, or which panes it matches does |

Each run starts with nothing asked, so a run that still depends on something asks again. One run
may name 16 panes and 4 filters.

`muster.every`, `muster.after` and `muster.at(at_ms, fn)` each return a timer, and `timer:cancel()`
stops it.
