# Lua plugins

Each daemon runs the built-in plugins in its data directory, in `plugins/<name>/`.

- `compaction` compacts an agent past `compact_at` and reminds it past `nudge_at`, each a percent,
  or past `compact_at_tokens` and `nudge_at_tokens`, counts of tokens, its settings in
  `[plugins.compaction]` (`zeno docs agents`).
- `conversation` sets the delivery new groups start with from `delivery` in
  `[plugins.conversation]`, `now` or `when_idle`. Left unset, groups start with the daemon's
  fallback. An explicit policy file takes precedence, and a running plugin can supply its own
  general or named defaults with `zeno.group_defaults` (section 11.8 of `docs/lua-plugins.md`).
- `files` has a file browser and a file viewer, as the pane types `files.browser` and `files.viewer`.
  `Open File Browser` in the omni bar, or `zeno action run files.open`, opens one beside the pane, in its
  directory and on its machine. In it, Return goes into a directory or shows a file beside the browser,
  `h` goes up and `/` filters. The viewer then follows the selection. It says when a file is not text,
  and Return shows it anyway. To start the browser somewhere else, use
  `zeno pane new --type files.browser root=~/src`.
- `helpers` tells a parent when its helper needs attention and closes orphaned helpers at rest.
  A disabled or failed plugin leaves orphaned helpers open.
- `models` shows each agent's model and effort, such as `opus·XH`, under the context bar in the
  agent list and in its header, in its family's color from `[plugins.models]`.
- `stalls` checks when a group is held up on a member, and tells the person about a long dialog, a long wait and a crashed agent in a pane nobody made.
  `zeno docs configuration` lists its timing settings.
- `tour` runs a ten-step interactive walkthrough in a dedicated practice window (`Zeno Tour`,
  `Resume Zeno Tour`, and `Toggle Tour Spotlight` in the omni bar, plus `Zeno Tour` in the
  Help menu, which starts a tour or goes on with a paused one). Its second act runs an offline demo agent, a hidden helper of it, an HTML canvas and a
  question for you, with no network or API key: the agent and helper are shell scripts it writes to
  `~/.zeno/tour/`. Each demo waits for you to press its button on the card. The tour closes the
  agent, helper and canvas when you leave their step, pause, or close the window.

A plugin can also define kinds of pane, in its `panes/`. `zeno docs pane-type-guide` builds one from an
empty directory, and `zeno docs pane-programs` says how to write one in a language other than Lua.

Your own plugins are the `init.lua` beside `config.toml`, which is the plugin named `user` and can
`require` any other `.lua` file beside it by its name (`require("helpers")` for `helpers.lua`), and
each directory with a `plugin.toml` in the `plugins/` beside it, which replaces a built-in plugin of
the same name. The plugins of the packages you installed (`zeno docs packages`) are sent too, and
a local plugin of the same name replaces one. Zeno sends them, with the `[plugins]` settings, to
every daemon it attaches whenever it reads `config.toml`, and again when one of them is saved
(`zeno docs configuration`); a daemon keeps what it was sent last and runs it after a restart too.
A plugin can listen, read panes and groups, keep a store and run timers, and ask the daemon to
compact or clear a pane, type a line at an idle agent, close an orphaned helper, or post as Zeno,
and it hears how each try ended in `intent.ended`. Each of those calls takes an `operation`, the
plugin's own name for the work, and returns a table: the `operation`, the `intent`, the `pane`, and
the try's number as `submission`. A call the daemon refused outright has no `submission`, and has
`outcome = "refused"` and a `reason` instead. A call whose operation is still in flight returns that
try's `submission` and asks for nothing again. What it asks about a pane on another machine is
carried to that machine's daemon, which checks its guards there.
The Lua API reference below describes this build. In the repository, `docs/contracts.md`
describes the design and `docs/lua-plugins.md` describes the runtime.

    zeno plugin list
    zeno plugin status compaction
    zeno plugin logs user --follow
    zeno plugin disable compaction
    zeno plugin check ~/.zeno/plugins/standup
    zeno plugin test ~/.zeno/plugins/standup --json

## What the daemons run

These ask every daemon the window is attached to, so a laptop and a devenv answer together;
with no window, or with `--no-window`, this machine's daemon answers. Each takes `--json`, which
prints `plugins`, one entry per plugin with the `machine` and `daemon` it is on, and `failed`, the
daemons that could not answer.

| Command | |
|---|---|
| `zeno plugin list` | Each plugin's summary, version, source (including a package's commit) and health: `running`, `degraded` (a handler was stopped), `stopped` (for memory), `failed`, `not loaded`, `disabled` or `shadowed`. |
| `zeno plugin show <name> [--daemon <id>]` | Print the loaded plugin's manifest, registrations and Lua source as the daemon holds them. |
| `zeno plugin status [name] [--sort cpu\|errors\|memory]` | Plugin health, registrations, store size, operations, and diagnostics for the current load. With no name it starts with who pushed the plugins each daemon runs, such as `Zeno 0.31.0 on studio`, and `--json` gives that as `pushes`. |
| `zeno plugin disable <name>` | Turns a plugin off until its daemon restarts. Its store is saved and kept. |
| `zeno plugin disable --all-user` | Turns off every plugin that is not built in, and every one loaded later, for a broken `init.lua`. Built-in plugins keep running, a built-in one a turned-off copy replaced among them; `zeno plugin enable <name>` brings that copy back over it. |
| `zeno plugin enable <name>` | Turns a disabled plugin back on, or reloads a degraded or stopped plugin. Exits 1 with the load error if the plugin fails to load. |
| `zeno plugin forget <name>` | Deletes the store of each plugin of that name the daemon no longer has, such as a package's copy that was removed, and keeps the store of each copy it has, running or not. Refused when it has a copy and nothing else of that name left a store. |
| `zeno plugin stop <name> [--daemon <id>]` | Ends an ephemeral plugin loaded by `zeno lua --watch`. `stop --all-ephemeral` ends every one and also accepts `--daemon`. |
| `zeno plugin logs [name]` | What the plugin logged, or every plugin with no name, from each daemon's own log. See below. |

Status shows CPU, memory, handler errors and breaker trips, exec activity, and intent calls and
refusals. It includes the last ten errors with their available Lua tracebacks. The daemon keeps
these measurements in memory for the current plugin load. Reloading changed code, restarting or
handing the daemon over starts fresh.

Use `zeno plugin show <name> --daemon <id> --json` to inspect a plugin on an attached daemon,
including plugins pushed to SSH daemons. Each entry in `plugins` gives the machine, plugin report,
manifest text, registrations, link rules, and a `files` object keyed by relative Lua path. Each
link rule has `preview_kind` set to `"function"` for a preview loaded on hover, `"fixed"` for a
fixed preview, or `null` when there is no preview.

A named stop without `--daemon` asks all attached daemons. If one stops the plugin, daemons
that did not have it are omitted from the output.

A plugin that is still working through events when its status is asked for has up to 2 seconds to catch
up, and its row then says how it stood when it last finished one.

Use `zeno plugin status --sort cpu` to see the busiest plugin first on each daemon. Sort keys
are `cpu` for total CPU time, `errors` for total handler errors, and `memory` for peak Lua memory.
Each sorts largest first and applies to text and JSON.

After editing a plugin, run `zeno plugin check <path>` to catch errors in its files, then run
`zeno plugin reload` and check `zeno plugin list` or `zeno plugin status <name>` for its state.
`zeno plugin reload` reloads the window's configuration and waits for the daemons to report
plugin load errors. It prints failures to stderr and exits 1. `zeno plugin reload --from-disk` reads
the plugins from this machine's disk instead of asking the window, and pushes them to this
machine's daemon, or with `--all` to every reachable SSH daemon too. It pushes no schedules. Each
plugin that did not load is printed to stderr as `<file>:<line>: <message>` and the command exits
1, so an agent editing `init.lua` learns of a mistake from the command it ran. A name after
`--from-disk` reports that plugin alone; the push is still every plugin. `zeno reload` with no
window reports the same way.

A plugin's load error also reaches the person as a notice in the window, once in ten minutes per
plugin and error.

## Running Lua without writing a plugin

`zeno lua` runs Lua on a daemon, with the API a plugin's handler has.

    zeno lua -e 'return zeno.panes()'
    zeno lua check.lua --json
    zeno lua - < check.lua
    zeno lua --watch -e 'zeno.on("pane.state", function(e) zeno.log.info("state", { to = e.to }) end)'

Without `--watch` the code runs once. The command prints what it printed and then its first
return value: a string as it is, anything else as JSON, nothing for `nil`. `--json` prints one
object, `{"result": ..., "output": "..."}`. A Lua error goes to stderr as
`<file>:<line>: <message>` and exits 1. The code may wait: a verb called with `await = true` and a
`zeno.exec` with no `on_exit` suspend it until they end. `--timeout` says how long it may take,
30 seconds unless given and 300 at most, and a script ended at its timeout exits 5 after printing
what it had printed. `--pane` gives the script a pane as an action gets one, and inside a pane
that is the pane it runs in. It cannot register a listener, a timer or an action; `--watch` is for
that.

`--watch` loads the code as an ephemeral plugin, which runs until something ends it:

| Run | It ends |
|---|---|
| In a pane | When that pane is closed for good. `--ttl 4h` adds a time. |
| With `--until-pane-closed <pane>` | When that pane is closed for good. |
| With `--detached`, or outside any pane | At `--ttl <time>`, or never with `--no-ttl`. One of the two, or `--until-pane-closed`, is required. |

A watcher tied to a pane on another machine than its daemon's, as one started in a pane on an SSH
machine is, ends when that pane is closed for good, just as a local one does (or when it closes, if
the far daemon is too old to report forgetting). `zeno plugin stop <name>` ends any watcher sooner, and so does its daemon ending or
being replaced by a newer one. `--name` names it; otherwise the command mints a name such as `lua_kqzd` and prints
it. The name must be one no plugin has. `zeno plugin list` shows it as `ephemeral` with what
ends it. Nothing of it is kept on disk, and a daemon runs at most 16.

Both forms go to the workstation's daemon from every pane, a pane on an SSH machine included,
where the window carries the request. `--here` runs the code on the daemon of the pane's own
machine, and `--daemon <id>` on any daemon `zeno window` lists.

## What plugins logged

`zeno plugin logs` prints what plugins wrote to each daemon's log: `zeno.log` records, `print`
output, the intents they asked for, their handlers' errors and timeouts, loads, and a refusal for
going over the rate limit. It includes slow handler steps and exec starts, endings and timeouts.
Each daemon reads its own log file and the one it rotated before it, about 8 MiB in all.

    zeno plugin logs user
    zeno plugin logs standup --level warn
    zeno plugin logs --daemon devenv --follow

It prints the newest 100 records from each daemon, oldest first, one a line: the time, the level,
the plugin, the event and its fields. A plugin's own `zeno.log.info("swept", { n = 3 })` reads
`2026-12-09T05:41:02.123Z info standup swept n=3`. With records from more than one daemon, each
line starts with its machine.

| Flag | |
|---|---|
| `-f`, `--follow` | Go on printing each record as it is written, until interrupted. |
| `--level <level>` | Only records at `trace`, `debug`, `info`, `warn` or `error` and above. |
| `--daemon <id>` | Ask only this daemon, by the id `zeno window` gives it. |
| `-n`, `--lines <n>` | How many of the newest records to print from each daemon first. `0` prints none, for `--follow`. |
| `--json` | One object a record: `machine`, `daemon` (its socket) and `record`, the record as the daemon wrote it. |

A daemon started with `ZENO_LOG=0` keeps no log and refuses.

## A pane's own settings

`zeno plugin set` gives one pane a plugin setting of its own, which beats every place in
`config.toml` for that pane. The pane's daemon keeps it for as long as the pane lasts, across a
restart, a handoff and a reopen. `--pane` names the pane; without it, the pane the command runs
in.

    zeno plugin set --pane otter compaction.compact_at 90
    zeno plugin set tidy.after 10m
    zeno plugin set --pane otter compaction.nudge_at --unset

The value is sent as JSON when it reads as JSON (`90`, `true`, `"two words"`), and as the word
itself otherwise (`none`, `10m`). The daemon checks it against the plugin's `plugin.toml` and
refuses a key the plugin does not declare, a setting declared `scope = "root"` (naming the root key
`[plugins.<name>] <key>`), a value of the wrong type, and a plugin it does not run. `--unset` takes
the pane's value away, so `config.toml` decides again.

A plugin's store is `~/.zeno/daemon/<install>.plugins/state/<plugin>.<source>.json`, saved within
a second of a write and whenever its daemon stops. A daemon handing its panes to a newer one hands
over each plugin's state as held in memory, so nothing waits on a save.

The source is `builtin`, `local`, `user`, or `package-` and a hash of the package's repository and
the directory of it the package is in, so a plugin that replaces another of its name starts with an
empty store and never touches the other's, and two packages of one repository keep a store each.
Take it away, and the plugin it replaced finds its store as it left it. A package whose `source` or
`path` in `config.toml` changes, even to another address of the same repository, starts with an
empty store.

## Actions and publications

Use `zeno action list` to list every core (`core.<binding>`) and plugin (`<plugin>.<id>`) action
from the open window's shared catalog, falling back to this machine's daemon when no window is
open. Run one by its qualified ID, with `--pane` for a target pane, `--daemon` for a specific
daemon, and arguments in `name=value` form:

    zeno action list
    zeno action run core.split_right --pane otter
    zeno action run standup.snooze --pane otter minutes=20

`core.close_tab` and `core.hide_tab` act on the tab that holds the pane `--pane` names, and on the
tab the keyboard is in when it names none.

An action registered on just one attached daemon runs there, even from a pane on another
machine. When several daemons register the same ID, use `--daemon <name>` to choose one. If
all copies declare `run_on = "workstation"` and exactly one is on the workstation, Zeno
picks that copy. With no window, the caller's daemon can run its own plugin actions.

Every core action runs in an open window, and `zeno action run` refuses one with `needs_window`
when no window is open. Those that open a field or a dialog for the person, such as
`core.rename_pane`, are marked `needs_window` in `--json`, and a program asking through the API is
refused them. A plugin action registered with
`interactive = true` in its spec, because its handler asks the person, needs a window too: it runs
from the omni bar or a key, and is refused `needs_window` when the CLI, the API or another plugin
asks for it.

Register an action with `zeno.action(name, spec, handler)`. Set `spec.args` to a table keyed by
argument name. Each entry is a table with a `type` of `string`, `int`, `number`, `bool`, `duration`,
`time`, `pane` or `enum`. An `enum` also needs a nonempty `values` list of strings. A `duration`
such as `2m` reaches the handler as milliseconds. A `time` such as `17:15` reaches it as the next
occurrence of that local clock time, in milliseconds since the Unix epoch.

Since Lua API 0.14 an action also takes a `file`, a table with the file's `daemon`, `machine` and `path`.
`zeno action run` makes one from a path, written as for a pane's type (`zeno docs pane-types`). From
anywhere else the caller gives the table. A `file` has no `default`, so an action that a key or the omni
bar runs too has to do without it.

`spec.pane` says whether the action is about a pane: `"required"`, `"optional"`, or `"none"`, which it is
when left out. Without one of the first two, `ctx.pane` is never set and `--pane` is refused.

Each argument can have a `help` string, a `default` value and `required = true`. If the caller
omits an argument, Zeno passes its default as written. With no default, a required argument must
be supplied and an optional argument is absent from `ctx.args`.

A handler's `ctx` holds `args`, `pane` (the record of the pane acted on), `caller_pane` (the record
of the pane the caller sits in, when it has one and this machine can see it), `interactive` (true
only for a person at a window), and `caller`: `omni`, `key`, `cli`, `api`, `plugin` or `canvas`.
A `canvas` caller is an HTML canvas's page running the action through `window.zeno`
(`zeno docs canvas`): `caller_pane` is the canvas, and `interactive` is true, since the person
is at the window the page is in. An action
for a pane on another machine runs on that machine's daemon with the same `caller`, `caller_pane`
and `interactive`.

Return a string to write to stdout, or return `nil` or nothing to succeed with no output. A result
table accepts four optional fields.

| Field | What it returns |
| --- | --- |
| `text` | Stdout as a string. Defaults to empty. |
| `stderr` | Stderr as a string. Defaults to empty. |
| `json` | A value that can be converted to JSON. Omit it when there is no structured result. |
| `exit` | A signed 32-bit integer exit status. Defaults to `0`. |

This action in the `standup` plugin takes one duration and returns both text and structured output.

```lua
zeno.action("describe_delay", {
  title = "Describe a delay",
  args = { delay = { type = "duration", required = true, help = "Delay to describe" } },
}, function(ctx)
  local delay_ms = ctx.args.delay
  return { text = string.format("Wait %d ms", delay_ms), json = { delay_ms = delay_ms } }
end)
```

    zeno action run standup.describe_delay delay=2m --json

The CLI interprets each value using its declared type and returns the action's exit status. With
`--json`, it prints `text` as `stdout`, alongside `stderr`, `exit` and the optional `json` result.
The omni bar, keybindings and daemon API can invoke actions too. If the CLI reports an unknown
outcome, the invocation may already have run.

`zeno events --json` prints the daemon's current plugin records in its first snapshot, then
record changes and custom events. A plugin can keep a record through a restart or handoff by
setting it with `durable = true`. Each record or event contains its `value` as JSON. Use
`zeno.array{}` for an empty list and `zeno.null` for a null inside a value. Custom events go to
current subscribers.

`zeno.json.encode` and `zeno.json.decode` turn the same values into JSON text and back, for a
program's `--json` output or an HTML canvas:

    local ran = zeno.exec({ "gh", "pr", "list", "--json", "number,title" })
    local prs, err = zeno.json.decode(ran.stdout)
    if not prs then return { exit = 1, stderr = err } end

`decode` returns nil and a reason for text that is not JSON, and `encode` raises on a value JSON
cannot hold, such as a function or a table that holds itself.

## Checking and testing a plugin

`zeno plugin check` and `zeno plugin test` run a plugin's code on this machine, in the
runtime a daemon loads it into, with no daemon and no window.

## What a plugin is

A directory:

    standup/
      plugin.toml      what it is, read without running any code
      init.lua         runs once at load; registers listeners, timers, actions, commands
      lib/*.lua        optional; reached with require("lib.name")
      tests/*.lua      optional; run by `zeno plugin test`

```toml
name = "standup"     # lowercase letters, digits and `_`; the plugin's id everywhere
version = "1.0.0"
api = "0.3"          # the lowest plugin API version it runs on
summary = "Tells the person about a pane that has stayed blocked."
impact = "Blocked panes are not brought to you"   # what is lost while it is broken

[settings]           # the settings it reads, each with a type
nudge_after = { type = "duration", default = "5m" }
quiet_hours = { type = "bool", optional = true }
```

The directory is called by the plugin's name. Zeno sends each plugin to a daemon under its
directory's name, so a daemon refuses `model-compaction/` holding `name = "model_compaction"`,
and `zeno plugin check` and `zeno pkg add` refuse it too.

Zeno reserves the name `core` for built-in actions such as `core.rename_pane`.

A setting's `type` is `string`, `string_list`, `int`, `number`, `bool`, `duration`, `percent` or
`enum`. An `enum` lists its `values`. A `string_list` accepts a TOML array of strings, including
`[]`, and Lua reads it as a sequence starting at index 1. A setting needs a `default` unless it is
`optional`. A setting read only from `zeno.config` may declare `scope = "root"` (the default is
`"pane"`), which refuses per-harness, per-directory, and per-pane placement.

Both commands also take a lone `init.lua`, or a directory holding one and no `plugin.toml`, and read
it as Zeno pushes the `user` plugin, which declares no settings: the `init.lua`, the `panes/`
with the modules in its folders, the `.lua` files directly beside them, which both can `require` by
name, and the `tests/*.lua` beside them. A directory with a type in `panes/` needs no `init.lua`.
Nothing else in the directory is read, so `zeno plugin test ~/.zeno` reads none of the plugins or
packages kept there.

The Lua API reference below opens with the plugin API version this Zeno serves and the oldest one it
still loads. A plugin that declares a version outside that range reports `needs_api`. Lua reads the
running version as the string `zeno.api_version`.

## `zeno plugin check`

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

The checker warns with the file and line when a direct exec call in an inline listener omits
`on_exit`, and when a `cwd` is made from a file's `path`, which leaves out the file's machine. A
warning leaves the exit status unchanged and appears in `warnings` with `--json`.

It reads each pane type in `panes/` too, and lists it with what its panes hold:

      pane types: 1
        standup.board (shell) in panes/board.lua

It warns about a `view.fields.<name>` that the type does not declare, and about a key that Zeno's
default keymap takes first. For a type whose code is a program (`zeno docs pane-programs`), it warns
when the program is in the plugin's directory, where only panes on your own Mac find it. It does not
run the program. A type that cannot be read is an `error:` line.

It exits 0 when the plugin loads and 1 when it does not, with an `error:` line for each problem:
a syntax error in any file, an error `init.lua` raised, a `plugin.toml` key that is wrong.
`init.lua` runs against a daemon that refuses everything, so a plugin that acts while loading
gets an intent that ended `refused` with `queue_full` back from the call and nothing happens.

## `zeno plugin test`

    zeno plugin test <PATH> [TEST]...

It runs each `tests/*.lua` file, or each `TEST` given in their place: a `.lua` file, or a directory
whose `.lua` files run, in name order. Every `t.case` in a file gets the plugin loaded fresh, an
empty store, and a clock that starts at 2026-01-01 00:00:00 UTC and moves only when the test moves
it. Nothing sleeps, and nothing reaches the network or the disk.

```lua
local t = require("zeno.test")

t.case("a pane blocked for five minutes is brought to the person", function()
  local otter = t.pane{ callsign = "otter" }
  t.state(otter, "blocked")
  t.advance("299s")
  t.expect_no_intent()
  t.advance("1s")
  t.expect_intent{ intent = "post", to = { "@human" }, pane = otter }
end)
```

It prints one line per case and exits 1 if a case failed, a file raised an error outside a
case, or no case ran:

    ok    tests/nudge.lua: a pane blocked for five minutes is brought to the person
    FAIL  tests/nudge.lua: the wait is a setting
          tests/nudge.lua:14: expected the intent {"intent":"post"}, and the plugin asked for nothing
    1 passed, 1 failed

With `--json` it prints one document: `plugin`, `ok`, `passed`, `failed`, and `files`, each with
its `cases` (`name`, `ok`, `error`, and `output`, the lines the case printed).

### The test library

Every call below except `t.case` and `t.eq` belongs inside a case. A call that changes the
world also delivers the events a daemon would send for that change, so what the plugin reads
and what it was told cannot disagree.

The Lua API reference below lists the fixture calls. `t.case` starts a fresh runtime for each
case. Use `t.advance` to run timers, `t.finish` to deliver an intent outcome and
`t.answer_post` to have the person answer a tracked post.

An intent is matched by the fields the plugin's call was given, plus `intent`, the verb's name
(`compact`, `clear`, `type`, `close`, `post`, `ring`), `operation`, and `submission`. A post's
`about` pane is matched as `pane`. To match a tracked post to the person, use `intent = "post"`,
`to = { "@human" }` and `track_reply = true`. Where a field is a pane, pass the pane
`t.pane` returned.

The test host keeps the rule for a repeated operation that a daemon keeps, described under "What an
intent comes to". A cancel is recorded and ends nothing by itself in a test: to say the daemon took
the work back, finish the try with `"cancelled"`. For `pane:compact` and `pane:clear`, the test
host and daemon apply the same validation. Each `focus` and `then_prompt` accepts up to 64 KiB
after trimming surrounding whitespace. A focus must fit on one line. A follow-up prompt may
contain line feeds and goes to the agent as a bracketed paste followed by Return. Both fields
refuse other control characters. Invalid text ends the try `refused` with `invalid` in a pane
running an agent.

`t.open_type` opens a pane of one of the plugin's own types, with its code running. The test presses its
keys, calls its methods and reads what it holds. A program that a load waits for takes the time its
`t.exec_fixture` says, so other keys can be pressed meanwhile:

```lua
t.case("a key stages, and says so once git has ended", function()
  local pane = t.open_type("shelf.repo", { args = { repo = { daemon = "devenv", path = "/src/app" } } })
  t.exec_fixture{ at = "5s" }
  t.key(pane, "cmd+ctrl+s")
  t.eq(t.view(pane).events, {})
  t.advance("5s")
  t.eq(t.view(pane).events[1].name, "staged")
end)
```

In a pane that draws rows, `t.key` presses any key, `t.type_text` types into the input or the filter that has
the keys, and `t.click` clicks on a row. `t.view(pane).rows` has the text of each row, and `t.rows(pane)` also its
parts with their colors. The pane is as large as `size` says, and `t.resize` changes that:

```lua
t.case("a narrow pane leaves out the sizes", function()
  t.file_fixture("/work/a.txt", "one")
  local args = { directory = { daemon = "local", path = "/work" } }
  local pane = t.open_type(".files", { args = args, size = { cols = 40, rows = 6 } })
  t.eq(t.rows(pane)[2].parts, { { text = "a.txt" }, { text = "3 B", dim = true } })
  t.resize(pane, { cols = 20, rows = 6 })
  t.eq(t.view(pane).rows[2], "a.txt")
end)
```

`t.drop` drops files on a pane, at a place in one that draws rows. A file is a path or a `{ daemon, path }`:

```lua
t.case("a file dropped on a directory is copied into it", function()
  t.file_fixture("/work/src/main.rs", "fn main() {}")
  t.file_fixture("/home/new.txt", "new")
  local pane = t.open_type(".files", { args = { directory = { daemon = "local", path = "/work" } } })
  t.drop(pane, { "/home/new.txt" }, { row = 2 })
  t.eq(t.view(pane).notice, nil)
end)
```

`t.reload`, `t.restart` and `t.handoff` start the code again with the fields the pane has saved, as a
daemon does.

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

## The verbs

A plugin acts on a pane or a conversation with verbs, which the API and the CLI share
(`docs/contracts.md`, section 4). Six of them queue a line for an agent, close a pane or reach a
conversation:

| Call | Does | Its own options |
|---|---|---|
| `pane:compact{...}` | Types the harness's compact line once the agent is ready. | `focus`, `then_prompt` |
| `pane:clear{...}` | The same for its clear line. | `then_prompt` |
| `pane:type_line(text, {...})` | Types a line at the agent's ready prompt. | `turn_by`: `"message"`, the default, or `"chore"`, a line nobody waits on an answer to |
| `pane:close{...}` | Closes the pane. | `with_parent` |
| `zeno.post{...}` | Posts a message as `@zeno`. | `to`, `group`, `between`, `about`, `body`, `delivery`, `options` |
| `zeno.ring{...}` | Repeats a member's wake for what it holds unread. | `group`, `member` |
| `zeno.msg.group_new(group, {...})` | Makes a group of `members`. | `members`, `policy` |
| `zeno.msg.group_set(group, {...})` | Changes the policy fields given, and keeps the others. | `policy` |
| `zeno.msg.group_add(group, members, {...})`, `group_remove` | Adds or removes a member, or a list of them. | |
| `zeno.msg.group_delete(group, {...})` | Deletes a group with its log. | |
| `zeno.msg.pause(group, {...})`, `resume` | Holds a group's wakes, or lets them go. | |

The rest type into a pane, make a pane or a canvas, or set something about a pane. Each takes the
pane as a record, an id or a callsign:

| Call | Does | Its own options |
|---|---|---|
| `zeno.pane.new{...}` | Makes a pane, as `zeno pane new` does with no window. | `run` or `command`, `directory`, `env`, `name`, `helper_of`, `hidden`, `quiet`, `show_in_sidebar`, `machine`, `tab`, `window`, `split`, `beside`, `ratio`, `floating`, `scope`, `rect`, `minimized`, `type`, `args` |
| `zeno.pane.move(pane, {...})` | Moves a pane across tabs or windows, onto another pane, or into a tab of its own, floats it over a tab or window, minimizes or restores it, or tiles it back. | `tab`, `window`, `split`, `onto`, `new_tab`, `name`, `floating`, `scope`, `rect`, `minimized` |
| `zeno.pane.resize(pane, {...})` | Moves a tiled pane's divider, or evens out its tab, row or column, as `zeno pane resize` does. | `direction`, `by`, `equalize` |
| `zeno.pane.set_rect(pane, rect, {...})` | Moves and resizes a floating pane in fractional `{ x, y, w, h }` coordinates. | |
| `zeno.pane.set_font_size(pane, size, {...})` | Sizes a pane's text: whole points from the configured size, or `"larger"`, `"smaller"` or `"reset"`. `zeno.pane.font_size(pane)` reads it back. | |
| `zeno.pane.focus(pane, {...})` | Focuses a pane, its tab, and its window, restoring and raising it when floating. | |
| `zeno.pane.rename(pane, name, {...})` | Names the pane, or takes its name away with nil. | |
| `zeno.pane.color(pane, color, {...})` | Colors it with a terminal hue or `#rrggbb`, or takes its color away with nil. | |
| `zeno.pane.quiet(pane, quiet, {...})` | Makes it quiet, or ends that with false. | |
| `zeno.pane.mark_unread(pane, {...})` | Marks an idle agent's finish unread. | |
| `zeno.pane.mark_seen(pane, {...})` | Marks its finish seen. | |
| `zeno.pane.hide(pane, {...})`, `zeno.pane.show(pane, {...})` | Hides it in a tab of its own with its agent running, and shows that tab again. | |
| `zeno.pane.restart(pane, {...})` | Ends its agent and starts it again in its session. | `env` |
| `zeno.pane.restart_type(pane, {...})` | Starts what its type runs again, leaving its program running. With `start_over`, what the type saved is forgotten first. | `start_over` |
| `zeno.pane.send(pane, {...})` | Types text, then keys, then Return, into any terminal pane at once. | `text`, `keys`, `enter`, `append`, `confirm`, `force` |
| `zeno.pane.reopen(pane, {...})` | Brings back a closed pane by its id, its callsign as it closed, or a record from `zeno.pane.reopenable()`, on this machine or a linked one. Takes no guards. | `machine`, `focus` |
| `zeno.pane.adopt(target, parent, {...})` | Makes a helper, or with `{ helpers_of = pane }` every helper of a pane, the helper of `parent`, on any machine. `helpers_of` takes no guards. | |
| `zeno.canvas.open{...}` | Makes a canvas pane holding a document. | `kind`, `body`, `url`, `image_type`, `title`, `name`, `beside`, `side`, `ratio` |
| `zeno.canvas.write(pane, {...})` | Replaces a canvas's document whole. | `kind`, `body`, `url`, `image_type`, `title` |

In `zeno.pane.new`, `tab` is a tab's id, or a pane's id for wherever that pane is: its tab, or its
window with `scope = "window"`. So `tab = ctx.pane.pane` opens one where the handler's own pane is.
With `split`, `beside` names the pane to split, and `ratio` is the share of the split that pane
keeps. `zeno.pane.move` takes `onto`, a pane to trade places with or, with `split`, to land beside,
and `new_tab = true` to give the pane a tab of its own, named by `name`. A tab's `layout` reads the
result back: the tree of its tiled panes, each split with its `axis` and `ratio`.

`zeno.pane.new` and `zeno.canvas.open` must name their `operation`. A plugin's code runs again
at every reload, and an unnamed call would make a second pane each time; a named one returns the
intent of the pane it already made. `command` is a list of words, which Zeno quotes into the
shell line `run` would give:

    local made = zeno.pane.new{ operation = "reviewer", helper_of = ctx.pane, await = true,
      command = { "acc", "--model", "opus" } }
    if made.outcome == "done" then zeno.pane.rename(made.pane, "reviewer") end

An intent that ended `done` says what the verb made: `pane` and `callsign` for a new pane or
canvas, `revision` for a canvas opened or written, and `program`, `killed` and `typed` for a
restart. With `beside` the canvas splits that pane, to the right unless `side` says otherwise, and
without it the canvas gets a tab of its own.

A canvas's `kind` is `"markdown"` or `"html"`, with the text in `body`. Since Lua API 0.10 it can
also be `"image"`, with the file's bytes in `body` and its media type in `image_type`, or `"url"`,
with the page's address in `url` and no `body`:

    zeno.canvas.open{ operation = "preview", kind = "url", url = "http://localhost:5173" }

`zeno.canvas.reload(pane)`, `zeno.canvas.back(pane)` and `zeno.canvas.forward(pane)` move a URL
canvas's page, as `zeno canvas reload`, `back` and `forward` do. `zeno.open_url(url)` opens a page
in your browser, as `zeno open` does. These four go through the attached Zeno window and take no
operation and no guards. Each returns true once the window is told, or nil and a reason. The Lua API
reference lists the reasons under each function.

Use `pane:type_line` to give an agent a line. It waits until the agent is idle at an empty prompt, so it
never types over a draft or into a dialog. Use `zeno.pane.send` for everything else: a command in a
plain shell, an answer to a dialog, or a key such as `esc`. It types at once, whatever the pane is
doing:

    zeno.pane.send(shell, { text = "make test", enter = true })
    zeno.pane.send(agent, { keys = { "down", "down" }, enter = true, confirm = true })

`confirm` reads the pane back, and the intent ends `done` only once the text shows or, for keys
alone, the pane changes. A send that was typed and could not be confirmed ends `unknown` with
`interrupted`. Read the pane before sending again, because the first send may have worked.

Do not send a secret. What a verb types is written to a file only your user can read, beside the
daemon's socket, so that a restart does not lose it.

`zeno.pane.read(pane, opts)` returns a terminal pane's text, on this machine or a linked one. It is
a read, so it takes no operation and no guards. Give it at most one way of choosing rows:

| Options | Reads |
|---|---|
| none | the newest page, up to 4 MiB |
| `rows = 20`, or `newest = 20` | the newest 20 rows |
| `from = 400`, with an optional `count = 50` | rows by number, from 400 |
| `turn = true` | what the pane's agent printed since it last went to work |
| `find = "error:"` | the number of each row where this text starts, ignoring ASCII case |

A page is `{ text, first_row, rows, oldest_row, end_row, turn_row, turn_moved }`, and `find` returns
`{ rows, alternate }`. A row keeps its number as older rows are trimmed, so a found row can be read
with `from`:

    local found, why = zeno.pane.read(pane, { find = "error:" })
    if not found then return "not read: " .. why end
    if #found.rows > 0 then
      local page = zeno.pane.read(pane, { from = found.rows[#found.rows], count = 10 })
    end

When `alternate` is true the rows number a full-screen program's screen, which `from` reads only
while that screen is showing.

A failed read returns nil and a reason: `no_pane`, `invalid` for a pane with no terminal, `cannot`,
`unreachable` when the machine's link is down or does not answer within 2 seconds, or
`peer_too_old`. `cannot` means that no turn has started, a search matched too much, or the result
does not fit the plugin's memory; ask for fewer rows. In a test, `t.pane_text` sets what a read
finds.

`zeno.pane.get(pane)` returns the fields that a pane's type makes public, with the pane's `revision`,
and `zeno.pane.get(pane, "path")` only that one. `zeno.pane.describe(pane)` says which fields, methods
and events the type has. Both work on a pane of any type, on this machine or a linked one, and a
terminal has none of them:

    local held, why = zeno.pane.get(pane, "path")
    if not held then return "not read: " .. why end
    zeno.log.info("shows", { path = held.fields.path })

    zeno.on("pane.type_event", { scope = "all" }, function(ev)
      if ev.field == "path" then zeno.log.info("moved", { pane = ev.pane }) end
    end)

`zeno.pane.items` reads the items of a list in a pane that draws rows, whatever is on the screen. The
second argument is the list's id, and may be nil when the pane has one list:

    local page = zeno.pane.items(pane, "files", { from = 1, limit = 50 })
    for _, item in ipairs(page and page.items or {}) do zeno.log.info(item.name) end

`zeno.pane.call` runs one of the type's methods and returns an intent, whose `result` is what the
method returned:

    local sorted = zeno.pane.call(pane, "sort", { by = "size" }, { await = true })
    if sorted.outcome ~= "done" then return "not sorted: " .. (sorted.message or sorted.reason) end

`zeno.pane.call_latest` is for a pane that follows another, such as a preview that follows a selection.
While one such call runs, only the newest of those that come after it is kept. It has no result, and
returns true, or nil and why the call was dropped:

    zeno.pane.call_latest(preview, "show", { file = ev.value.file })

A pane type's handler can call the pane it has just opened with `view:open_pane`. The call waits
until that pane is there. Calls from such a handler go out once the handler has succeeded, so there
`call_latest` always returns true, and the run log says when one was dropped.

A failed read returns nil and `no_pane`, `invalid` for a field or a list the pane does not have,
`unreachable`, `peer_too_old`, or `cannot` when the result does not fit the plugin's memory. In a test,
`t.pane_type` sets what all three find.

The `zeno.msg` group verbs do what `zeno msg group`, `zeno msg pause` and `zeno msg resume` do, for a
group on this machine or a linked one. `group` is a group or its name, and a member is a name, a pane
or `"@human"`:

    local made = zeno.msg.group_new("review", {
      operation = "review:" .. ticket,
      members = { director, reviewer, "@human" },
      policy = { membership = { director.pane }, delivery = "when_idle" },
    })
    if made.reason == "exists" then zeno.msg.group_add("review", { director, reviewer }) end

The plugin makes the group as Zeno, which is never a member, so `members` names at least one.
`policy` takes the fields `zeno.group_defaults` takes: `group_new` lays them over what a new group
starts with, and `group_set` over what the group has. `paused` is a field of `group_new` alone. No
group's `membership` holds a plugin, so one can change a group that only its director may. A refusal
has changed nothing, and its `message` says why. A change the group already shows, such as pausing a
paused group, ends `done` with `already`.

`zeno.msg.open(group, opts)` shows the person a group's conversation and moves the keyboard to it, as
`zeno msg open` does. A group has one conversation pane: if it is open on any machine, that pane is
brought forward, and otherwise one is made on the person's machine. It goes to the right of the pane
the keyboard is in, or where `tab`, `window`, `split`, `floating`, `scope`, `rect` and `minimized`
say, which mean what they do for `zeno.pane.new`. `hidden = true` makes the pane without showing it.
With `hidden` or `minimized`, a pane that is already open is left where it is.
The person has to be in the group. `zeno.msg.close` closes the pane, named by the group or by the
pane, and leaves the person in the group:

    local shown = zeno.msg.open("review", { split = "down", await = true })
    if shown.reason == "not_member" then zeno.msg.group_add("review", "@human") end
    zeno.msg.close("review")

`zeno.msg.history(group, opts)` returns a page of a group's log, on this machine or a linked one. It
is a read too. With no options it is the newest 100 entries. `limit` asks for another number, up to
1000, and `after` and `before` take entry numbers and leave those two entries out. This reads a
whole log, newest page first:

    local before
    repeat
      local page, why = zeno.msg.history("review", { before = before })
      if not page then return "not read: " .. why end
      for _, entry in ipairs(page.entries) do
        if entry.what == "post" then print(entry.number, entry.post.author, entry.post.body) end
      end
      before = page.entries[1] and page.entries[1].number
    until not page.more

A page is `{ group, entries, more, held_after, deleted }`, with its entries oldest first. `more` says
that older entries of the range were left out, because of `limit` or because a page holds at most
4 MiB. No entry at or below `held_after` is kept. `what` names the field that holds the rest of an
entry: `post`, `made`, `joined`, `left` or `changed`.

A failed read returns nil and a reason: `no_group`, `cannot` when the page does not fit the plugin's
memory, `unreachable` when the link to the machine that keeps the group is down or does not answer
within 2 seconds, or `peer_too_old`. In a test, `t.group_log` sets a group's log, and `t.post` adds to
it.

`zeno.forward.open(pane, { port = 3000 })` makes a port a pane's processes listen on reachable from
the Mac, and its intent ends with the `url`. It opens no browser. `port` is needed only when the pane
listens on several. For a pane on an SSH machine it makes an SSH forward that belongs to the pane: a
second call finds the same one, and a window removes it once the pane has closed. This finds
a pane's dev server, whichever machine it runs on:

    local opened = zeno.forward.open(pane, { await = true })
    if opened.outcome == "done" then
      print(opened.url)
    else
      print("not opened: " .. (opened.message or opened.reason))
    end

`zeno.forward.add{ machine = "devenv", listen = 8080, to = 3000 }` makes one that stays until
`zeno.forward.remove(id)`, as `zeno forward add` does. Each end is a port or a Unix socket's absolute
path, `listen = 0` takes any free port, and `reverse = true` listens on the SSH machine instead. The
intent ends with the forward's `id` and the address it got as `listen`. `zeno.forward.list(machine)`
returns the forwards of one machine or, with no argument, of all.

These work only in a plugin running on the Mac, where the SSH links are held. On an SSH machine they
are refused `unsupported`, so a plugin there cannot open a port on the Mac. In a test, `t.forwards`
sets the list.

`zeno.canvas.read(pane)` returns a canvas's document as it was last written: `revision`, `kind`,
`body`, `title`, and `image_type` for an image. It is a read, so it takes no operation and no
guards. For a pane with no canvas to read it returns nil and a reason: `no_pane`, `cannot` for a
pane that holds no canvas, `unreachable` when its machine's link is down, or `peer_too_old` when
the machine's daemon is too old to serve it.

`pane:close{ with_parent = true }` closes a helper as part of its parent's closing, so reopening the
parent reopens it. The helper must be an orphan, at rest, with no agent starting or restarting.
The daemon also checks that nobody took it over.

A post's `to` is a participant's name, the id of a pane, or a list of them. It goes in `group`
when one is named. With `between`, a list of two or more participants or panes, it goes in their
conversation: the group of exactly them, otherwise the only group they all share, otherwise a new
group of exactly them. With neither it names one recipient and goes to that recipient's own
conversation with Zeno. `about` is the pane `expect` and `unless` are checked against; left
out, it is the post's one recipient when that is a pane. A helper's parent is told with
`zeno.post{ to = pane.parent, between = { pane.pane, pane.parent }, about = pane, body = ... }`.
A plugin's post takes no `answering`: it is posted as Zeno, whom nobody asks.

If the pane's daemon must check the post or the conversation belongs to another daemon, the
intent can wait for that daemon to answer. `zeno plugin logs` shows `plugin.intent.held` with
the reason. `zeno plugin status` lists in-flight operations, with their verb, submission, pane
when known, and reason for waiting. Its JSON gives these as `pending_intents`.

`zeno.ring` ends `done` when the wake was handed to the member's doorbell, and is refused
`woken` when the member was already rung for what it holds and `nothing_held` when it holds
nothing.

Use `zeno.post{ to = "@human", track_reply = true, ... }` to receive the person's reply.
Tracking defaults to false and requires `@human` as the sole recipient. Without `group` or
`between`, the post goes in the person's conversation with the `about` pane, or in the person's
own conversation when it names no pane. `options` appear as buttons, `recommended` marks one
of them, and `no_reply` says the post needs no answer. The `about` pane can be working while
the post is made. `delivery = "when_idle"` delays the wake for an agent recipient. The post is
already in the conversation's log.

When the person picks an option or types a reply, the plugin receives `msg.answered` with the
post's `operation`, `pane` and `data`, and either `answer` for the option picked or `reply` for
the text typed. `group` names the conversation, and `question` and `entry` are the numbers of
the post and its answer. The answer wakes nobody else in the conversation. Zeno refuses an
answer an agent posts `--as @human`.

The conversation's home daemon stores the tracking metadata in the post, so the plugin still
receives the operation and data after forgetting the operation. Zeno can replay an answer on
reload, restart or reconnect until every matching listener succeeds. It waits while the
publishing plugin is absent, disabled or has no listener. Zeno drops it when the pane is
forgotten or the home drops the record.

The home daemon forwards the answer to the publishing plugin's daemon. For a conversation on a
linked daemon, `group` includes that daemon's name (`review@devenv`). A tracked post requires
protocol 1.21 on every hop to the home. Zeno refuses it with `peer_too_old` before writing the
post if a hop would lose the tracking metadata.

## What an intent comes to

The Lua API reference lists the options shared by the verbs and those specific to each verb.

The daemon that owns the pane checks guards when it takes the try and again when it acts.
`pane:expect("session", "rest")` copies the pane's current session and rest into a guard. Use
`false` for an absent field, an episode number or field table for an episode, and a holding from
`zeno.holding()` to guard a delivery. Each verb accepts the guards it can check.

An `intent.ended` outcome of `done` means the agent took the line. For a post it means the
message was stored and rung, for `ring` that the wake was queued, and for `close`
that the pane closed. A failed guard ends the try with `outcome = "refused"` and
`reason = "guard"`. A compaction or clear with a follow-up ends at `step = "line"` before that
follow-up or at `step = "then"` afterward.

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

A `cancelled` try may be repeated at once, and one refused with `rate_limited` waits a minute.
One that gave up `unreachable` waits at least 5 seconds, however short `retry_after` is: a
machine on the way could not be reached, and repeating at once would only ask it again. After
`unknown` with `no_answer`, `retry_after = false` uses the default exponential delay. A call
refused outright, for example with `queue_full`, has no `submission` and follows the same pacing.
Calling it in a loop reaches the daemon once per wait.

The intent a call returns, and `intent.ended`, carry `attempt`: how many tries in a row ended
without `done` for a reason other than a guard. `data = { ... }` on a call, at most 4096 bytes as
JSON, comes back in both.

`pane:intent(operation)` and `zeno.intent(operation)` return what is remembered of an operation,
or nil. `pane:forget(operation)` and `zeno.forget(operation)` cancel it and free its name, so the
next call under the name acts again.

The runtime remembers at most 64 operations for a pane and 2048 for a plugin, and drops the oldest
ended one past either. An ending is also dropped a day after it, once its pane is forgotten. A call
under a dropped name asks the daemon again. `zeno plugin status` says how many are remembered and
how many were dropped for room. A reload, a restart and a handoff keep what is remembered, and a
try that ended meanwhile is read back from the daemon at the load with no `intent.ended`. A call
with no `operation` is forgotten when it ends.

When a plugin is turned off for a pane, what it has in flight there is cancelled.

So a plugin that wants something done once for each occasion puts the occasion in the name, as
`"threshold:" .. pane.pane .. ":" .. crossing`, and a plugin that wants it done at least once calls
again under a new name after `interrupted`.

A try for another machine is sent again by the daemon when the link returns, and the plugin does
nothing. A try nobody answered by its deadline ends `unknown` with `no_answer`, and one that was
never sent ends `gave_up` with `unreachable`.

`pane:cancel(operation)` and `zeno.cancel(operation)` take back an operation's queued work and
return nothing. If a cancel stops a try, that try ends `cancelled`. After `unknown` with
`no_answer`, cancel still reaches the daemon that may have work queued for the try.

A guarded post is checked just before it is stored or sent to its group's home, and a context that
changes after that is not caught.

`pane.facts` comes when a report changes the facts, not for every report. `resync` comes after
events were dropped: what `zeno.panes()`, `zeno.groups()` and `zeno.holding()` return is
current, but a dropped `msg.posted` and its body are gone.

A pane's `last_input_at_ms` is the time it last accepted input, including a doorbell wake. Lua reads
the current value for a pane on its own daemon and the last published value for a linked pane.
Typing alone does not send a pane event.

`ui.pick`, `ui.input` and `ui.confirm` suspend an action's handler on a question for the person who
ran it, shown over the window they ran it from. They return the option picked, the text typed or
`true`, or nil when the person presses Escape or closes the window. Once the window has closed,
asking again raises an error. Only an action a person ran from a window, with the omni bar, a key or
a menu, can ask. In any other, each call raises.

    zeno.action("rename", { title = "Rename", pane = "required", interactive = true },
      function(ctx)
        local name = ui.input{ title = "New name", placeholder = "reviewer" }
        -- The person may have taken minutes to answer, so read the pane again before acting on it.
        local pane = zeno.pane(ctx.pane.pane)
        if name and pane then pane:store():set("name", name) end
      end)

`ui.pick` takes a list of strings, or of tables that say more about each option. With
`multiple = true` the person ticks any number of them, with Tab or a click, and Return accepts:

    zeno.action("restart", { title = "Restart services", interactive = true }, function()
      local ids = ui.pick{
        title = "Restart which services?",
        multiple = true,
        options = {
          { id = "checkout-api", label = "Checkout", detail = "changed in the last commit",
            section = "Suggested", selected = true },
          { id = "accounts", section = "All services" },
        },
      }
      if not ids or #ids == 0 then return end
      -- ...
    end)

It returns the ids ticked, in the order you listed them: `{}` when the person accepts with nothing
ticked, and nil when they dismiss it. Only `id` is required. Without `multiple`, it returns one id,
and `selected` marks the option it starts on.

`ui.confirm` is for something the person should read before it happens:

    zeno.action("drop", { title = "Drop the database", interactive = true }, function()
      local yes = ui.confirm{
        title = "Drop the production database?",
        body = { markdown = "Customers are **using** it now." },
        confirm = "Drop it",
        tone = "error",
        type_to_confirm = "production",
      }
      if not yes then return end
      -- ...
    end)

Only `title` is required. `tone` is `neutral`, `info`, `success`, `warning` or `error`. With
`type_to_confirm`, the button works once the person has typed that text exactly. Return presses the
button, except when `tone` is `error` and there is nothing to type: that takes a click or
Command-Return.

A test runs one with `t.run_action(name, args, { interactive = true })`, and answers it with
`t.answer_prompt` or `t.dismiss_prompt`. `t.answer_prompt{ "accounts" }` answers a pick of several
with the ids ticked. `t.answer_prompt(true)` confirms a `ui.confirm`, and
`t.answer_prompt("production")` types that text and confirms.

A verb called with `await = true` suspends an action's or a command's handler until the try ends,
and returns the intent as it ended. Anywhere else the call raises: a listener hears
`intent.ended` instead. The caller of the action or command waits up to 30 seconds for its answer;
the handler goes on whenever the try ends.

    zeno.action("retire", { title = "Close when idle", pane = "required" }, function(ctx)
      local ended = ctx.pane:close{ expect = { state = "idle" }, await = true }
      if ended.outcome ~= "done" then return { exit = 1, stderr = "not closed: " .. ended.reason } end
      return "closed"
    end)

In a test, `t.run_action` returns `{ waits = true }` for a handler that waits, and `t.resumed()`
returns how it went on once `t.finish` has ended the try.

A post about a pane on another machine that names no group, or carries a guard, is carried to the
daemon that runs the pane, which checks the guard and posts.

## Watches

A watch is a function the runtime runs again whenever what it reads may have changed, so a plugin
states what should be so for a pane and leaves the timing to the runtime:

    zeno.watch_panes({ "pane.facts" }, { harness = "claude" }, function(pane)
      if (pane.facts.context_used or 0) >= 80 then
        pane:compact{ operation = "threshold:" .. pane.context_generation }
      end
    end)

`zeno.watch_panes(kinds, filter, fn)` runs `fn(pane)` once for each pane the filter matches:

- when the plugin loads, and when a pane opens, reopens or starts to match;
- when an event of one of `kinds` is about the pane, or about a group it is in;
- after `resync`, `config.changed`, `daemon.started`, and a machine's link coming up;
- when an intent that run called ends, and again at that intent's `retry_at_ms`;
- when the run asked for it with `zeno.again`, or the plugin calls `watch:run(pane)` on what
  `zeno.watch_panes` returned.

The filter is the one `zeno.panes` and an action's `when` take. Every field given must match, and a
list of tables matches when any one of them does:

    zeno.panes{ harness = { "claude", "codex" }, directory = "~/src/shop", floating = false }
    zeno.panes{ { state = "blocked" }, { quiet = false, daemon = "remote" } }

`selection = true` works only in an action's `when`. The action is offered while text is selected in
the pane, and its handler reads that text from `ctx.selection`:

    zeno.action("quote", { title = "Quote", menus = { "pane" }, when = { selection = true } },
      function(ctx) return "> " .. (ctx.selection or "") end)

A key bound to the action runs it with nothing selected too, and the CLI and the API never pass a
selection, so `ctx.selection` can be nil. Zeno refuses to run the action with more than 256 KiB
selected. An error your handler raises while it holds a selection is replaced with "The action on the
selected text failed.", since it could repeat the text; catch it with `pcall` to say more.

To choose the panes yourself, mark each with `pane:tag("deployable")` and filter on
`tag = "deployable"`. Tags are never drawn, and go when the plugin unloads or the daemon restarts or
is upgraded, so set them again as the plugin loads. `pane:untag` takes one off.

The Lua API reference lists the fields under "Pane filter". `zeno.watch(kinds, fn)` is the same for
no pane: `fn()` runs once each time, and `watch:run()` takes no pane.

`pane.can`, what the pane's harness lets Zeno do, is `nil` on a pane with no harness: a shell, a
canvas, a conversation, or a pane whose agent has exited. A watch that matches every pane checks
`pane.harness` or `pane.can` before reading `pane.can.compact`; an unguarded read fails the run,
counts toward the circuit breaker, and fails under `zeno plugin test` too, where a `t.pane`
with no `harness` has no `can` either.

Several changes that arrive together lead to one run. Listeners run first, then watches: plugins
in the order they layer, a plugin's watches in the order it registered them, and panes by id. A
watch is not run for a pane the plugin is turned off for. Watches are registered in `init.lua`,
count with listeners toward the limit of 256, and are stopped by the circuit breaker as a listener
is.

`zeno.again`, called inside a run, asks for one more run of that watch for that pane:

| Call | The run comes |
|---|---|
| `zeno.again{ after = "30s" }` or `{ at_ms = ... }` | at that time; of several, the earliest |
| `zeno.again{ pane = other }` | when anything about that pane changes, or its machine's link does |
| `zeno.again{ panes = { parent = pane.pane } }` | when a pane the filter matches changes, or which panes it matches does |

Each run starts with nothing asked, so a run that still depends on something asks again. One run
may name 16 panes and 4 filters.

`zeno.every`, `zeno.after` and `zeno.at(at_ms, fn)` each return a timer, and `timer:cancel()`
stops it.

## Example: a toggleable scratchpad

Zeno ships no built-in scratchpad workflow. You can build one in `~/.zeno/init.lua` from
workspace actions, floating placement, and the plugin store.

The action below uses `run_on = "workstation"` so triggering it from a local pane or an SSH
machine's pane always runs on the workstation daemon, where window state and the scratchpad's
stored ID live. The first call creates a quiet window-scoped float and focuses it. Subsequent
calls minimize it when visible, restore and focus it when minimized, move it onto the active
window if it drifted elsewhere, and recreate it if you closed it. The action reports an error
when a pane operation fails.

```lua
local RECT = { x = 0.15, y = 0.15, w = 0.7, h = 0.65 }

local function failure(result)
  if result.outcome ~= "done" then return { exit = 1, stderr = result.reason or result.outcome } end
end

local function show(pane)
  return failure(zeno.pane.focus(pane, { await = true })) or "shown"
end

zeno.action("scratchpad", { title = "Toggle scratchpad", run_on = "workstation" }, function(ctx)
  local win = ctx.window or (zeno.window.focused() or {}).id
  if not win then return { exit = 1, stderr = "no focused window" } end

  local id = zeno.store:get("scratchpad_pane")
  local pane = id and zeno.pane(id) or nil
  if not pane then
    local seq = (zeno.store:get("scratchpad_seq") or 0) + 1
    assert(zeno.store:set("scratchpad_seq", seq))
    local made = zeno.pane.new{
      operation = "scratchpad-new-" .. seq,
      name = "scratchpad",
      quiet = true,
      floating = true,
      scope = "window",
      window = win,
      rect = RECT,
      await = true,
    }
    local err = failure(made)
    if err then return err end
    assert(zeno.store:set("scratchpad_pane", made.pane))
    return show(made.pane)
  end

  local f = pane.floating
  if f and f.scope == "window" and f.window == win then
    if not f.minimized then
      return failure(zeno.pane.move(pane, { minimized = true, await = true })) or "hidden"
    end
    return show(pane)
  end

  local moved = zeno.pane.move(pane, {
    floating = true, scope = "window", window = win, rect = RECT, minimized = false, await = true,
  })
  return failure(moved) or show(pane)
end)
```

Bind it to a key in `config.toml`:

```toml
[keymap]
user.scratchpad = "cmd+shift+s"
```
