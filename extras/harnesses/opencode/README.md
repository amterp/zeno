# OpenCode, telling Muster about itself

An OpenCode plugin that reports what a session is doing to the Muster daemon that owns its pane:
whether it is working, waiting on you or idle, its model, how full its context is and what it has
cost, and the session's id. The daemon keeps it on the pane's record, so it outlasts the app and
arrives from a devenv the same as from this machine.

The plugin mints a delegated attachment token (`MUSTER_PANE_TOKEN`) with
`"$MUSTER_DAEMON" delegate mint`, passes it in the environment to `"$MUSTER_DAEMON" report` and
OpenCode's `shell.env` hook, and rotates it when switching top-level sessions. If
`MUSTER_PANE_TOKEN` is already set in the environment (for example, by an `opencode attach`
wrapper), the plugin uses that token as-is. Outside a Muster pane `$MUSTER_DAEMON` is not set, and
the plugin does nothing.

## Installing

Copy or link `plugin/muster.js` into OpenCode's plugin folder, for every project. `muster
harness install opencode` prints these lines with the path of the plugin the running Muster
carries, and runs nothing: OpenCode's own `plugin` command installs npm modules, not a file.

```sh
mkdir -p ~/.config/opencode/plugin
ln -s /path/to/muster/extras/harnesses/opencode/plugin/muster.js ~/.config/opencode/plugin/muster.js
```

or into one project's `.opencode/plugin/`. OpenCode loads every file in that folder as it starts.
The file has no dependencies.

It was measured against OpenCode 1.18.34. OpenCode's free models refuse 1.3.15, which is why
nothing older was checked (`docs/observations/opencode-1.18.34.md`).

## What it reports

Each report says the state its event means, and that state outranks what Muster reads off
OpenCode's screen, so an OpenCode update that changes its screen does not change what Muster
shows:

| Event | State |
|---|---|
| `session.status` busy | working |
| `permission.asked` | waiting on you |
| `permission.replied` | working |
| `session.idle` | idle |

OpenCode ends every turn with `session.idle`: one that finished, one ended with Esc, and one ended
by refusing a permission. So a turn interrupted reads idle at once. A new session forgets the last
one's facts, and reports its id.

A sub-agent runs in a session of its own, which starts and goes idle inside the main session's
turn. The plugin leaves those sessions' turns out, so the pane reads working until the main
session is done, but counts a sub-agent's permission prompt, which holds the whole session up, and
what it spends. Switching to an earlier session reports that session's id and starts its spend
afresh.

After each assistant message it reports the model, the tokens in the context and the size of the
model's window, which OpenCode's own provider list gives, and what the session has cost so far. A
free model costs nothing.

For a short message typed into an idle prompt, the plugin reports the text and ID of the saved
user prompt when OpenCode prepares it for the model. Muster marks the carried message read when
that prompt contains the wake it typed.

After each completed tool call in the top-level session (`tool.execute.after`), the plugin passes
`--read-messages at-work` to `report` and appends any unread `--now` messages to the tool's output
so the model sees them in the same turn. Sub-agent tool calls are ignored so sub-agents do not
consume the main session's messages.

## Not here yet

- **Waiting declared.** Claude Code's and Codex's adapters tell the model, as a session starts, how
  to say it ended a turn to wait on its own work. Whether a plugin can add to OpenCode's context
  that way was not measured.
- **Sub-agents counted.** The sessions are seen, and left out, but not counted.

Because the plugin exports `MUSTER_PANE_TOKEN` through `shell.env`, any nested agent started from
OpenCode's shell (such as `opencode run`, `claude -p`, or `codex exec`) inherits that token, skips
Muster's process-group walk, and can act as the OpenCode pane for `muster msg` and matching-agent
or unnamed reports. Start nested agents as
`env -u MUSTER_DAEMON -u MUSTER_PANE -u MUSTER_PANE_TOKEN ...` when they should be sessions of
their own.

## What was checked

`crates/muster-daemon/tests/daemon/harness_hooks.rs` runs the plugin under `node` on the events
OpenCode 1.18.34 was recorded publishing - a turn, a refused permission, a turn ended with Esc,
and a sub-agent's session - pins every report it makes, and verifies `tool.execute.after` message
delivery (including against a real `muster-daemon`). `crates/muster-daemon/tests/daemon/opencode_live.rs`
(`./dev --opencode`) checks the live plugin on OpenCode 1.19.6, including delivering a `--now`
message to a working pane at its next tool call.
