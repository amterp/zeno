# Codex, telling Zeno about itself

Codex hooks that report what a session is doing to the Zeno daemon that owns its pane: whether
it is working, waiting on you or idle, how many sub-agents it runs, its model and how full its
context is. The daemon keeps it on the
pane's record, so it outlasts the app and arrives from a devenv the same as from this machine.

Every hook calls `"$ZENO_DAEMON" report`, which every Zeno pane can reach: `$ZENO_DAEMON` is
the daemon's own executable, and `$ZENO_DAEMON_SOCKET` says where it listens. Outside a Zeno
pane neither is set, and nothing here does anything. Codex runs hooks outside its sandbox, with
the session's environment, so they reach the daemon whatever sandbox the session has.

## Installing

`zeno harness install codex` installs it as a Codex plugin, from the adapters the running
Zeno carries, and turns off Codex's shared app-server (below). By hand, from this checkout:

```sh
codex plugin marketplace add /path/to/zeno/extras/harnesses/codex
codex plugin add zeno-codex@zeno
codex features disable daemon_auto_start
```

Codex runs a hook only once it is trusted: a session asks about new hooks before it starts,
"Hooks need review", or review them in `/hooks`. Or copy `plugin/hooks/hooks.json` to a trusted
project's `.codex/hooks.json`, which is the same format.

With `refresh_adapters_at_launch = true` in `config.toml`, once you have installed or refreshed the
adapter yourself, the Zeno app refreshes its local Codex plugin in the background at launch when
its content changes; otherwise run `zeno harness refresh
codex` after updating Zeno. Restart Codex and review the changed hooks in `/hooks` afterward. Unchanged hooks are
left alone. On an SSH machine, run the install again after updating Zeno, or use
`zeno harness refresh codex` to refresh only an existing installation.

Codex records the marketplace by its resolved path, which on an SSH machine is the version
`~/.zeno/extras` pointed at. User-initiated `zeno harness install codex` registers
`~/.zeno/extras/harnesses/codex` and replaces any conflicting `zeno` marketplace registration
first. Unattended `zeno harness refresh codex` never removes a marketplace registration: if Codex's
`zeno` marketplace points at another source (such as an earlier versioned SSH directory after an
upgrade, or another checkout), refresh leaves it alone and points you to `zeno harness install
codex`. When Codex cannot list its marketplaces, refresh fails with Codex's reason; `zeno harness
install codex` registers this directory over the broken one. Adding the plugin again turns it on, so
a refresh leaves a plugin you turned off as it is, copy included; turn it on before refreshing, or
install again. When `codex plugin list` does not answer within ten seconds, as when Codex waits on
the network, refresh reads Codex's `config.toml` instead, and goes on only if that plainly turns the
plugin on.

This directory is the `zeno` marketplace: `.agents/plugins/marketplace.json` offers Codex one
plugin, `plugin/`, which is what Codex copies. `adapter.toml` says how Zeno installs it, and the
install, refresh and copy-check programs in `helpers/` need Python 3 (`zeno docs adapters`).

## What the hooks report

Each hook reports the state its event means, and that state outranks what Zeno reads off
Codex's screen, so a Codex update that changes its screen does not change what Zeno shows:

| Event | State |
|---|---|
| `UserPromptSubmit`, `PostToolUse` | working |
| `PermissionRequest` | waiting on you |
| `Stop`, `Interrupt` | idle |

Esc ends a turn with `Interrupt` and no `Stop`, and so does declining a command at its approval
prompt; a message queued while Codex works and sent with Esc fires `Interrupt` and then
`UserPromptSubmit`. How long Zeno keeps believing a report, and when it reads the screen
instead, is the same for every harness: `extras/harnesses/claude/README.md` has it.

`SubagentStart` and `SubagentStop` count sub-agents. `SessionStart` forgets the last session's
facts when a new session starts or `/clear` runs. Codex fires it with the session's first prompt,
not when it opens.

`SessionStart`'s `source` and `PostCompact` tell Zeno the agent's context was cleared or compacted,
which the API gives a client on the pane (`zeno docs api`). `/new` reads as `startup`, as a process
starting does, and counts when the agent held another session. A clear is dated at the prompt after
it, the first Codex runs a hook for (`docs/observations/codex-0.166.0.md`, section 3).
`PostCompact` also reports the context the compaction left, from the count Codex writes after it,
since no turn ends to report it (`docs/observations/codex-0.167.0.md`, section 3).

A typed `/compact` runs `PreCompact` and `PostCompact` with trigger `manual`. The adapter
reports its start and its completion so Zeno can stop counting an old working report even
if the status line keeps repainting. The completion leaves a newer turn's working report in
force, including a turn started by queued input. An automatic compaction can happen mid-turn,
so its hook reports the context change alone.

A turn can end without a hook. Zeno lets a working report expire after ten seconds without
terminal output. If Zeno has seen the terminal progress bar run and clear, ten seconds at an
empty composer with nothing above it changing can also end the report. This requires the screen
rules to have read the agent working at least once. A session that never shows terminal progress
needs ten seconds of quiet output for the screen-based fallback.

`SessionStart` also reports the session's id, which lets Zeno resume it after a restart. It
needs nothing installed, since `zeno-daemon report` reads the id out of the hook's input itself.
Wakes are typed into Codex's visible composer. A draft holds the wake until it is sent or cleared;
a ring at work still joins the running turn (`zeno docs msg`).

Zeno does not use `codex queue`: `/new` keeps the old conversation loaded and leaves its id
reported until the first new prompt, so a queued wake can start a turn in that old conversation.
Codex can also retain a queued notification after its message is read and replay it on resume.
An older Zeno may already have stored such notifications. A turn they start in an earlier
conversation can still consume the pane's messages through these hooks, and end a sender's wait,
without the visible conversation seeing them. Start a fresh Codex process to isolate a new
assignment. `docs/observations/codex-0.166.0.md` records the transitions and limits.

When Codex starts a session, `/clear` empties one or a compaction ends, another `SessionStart`
hook runs `"$ZENO_DAEMON" session-start`, which adds the pane's callsign and the `zeno` verbs worth
reaching for to the context. The daemon prints the text, so it matches the Zeno running the pane.
`ZENO_SESSION_START=off` turns it off. `skills/zeno/` is the `zeno` skill, which Codex loads with
the plugin.

In a Zeno pane, `SessionStart` also adds one line to the session's context: when Codex ends a
turn to wait on work it started, it first runs `"$ZENO_DAEMON" report --waiting "<what>"`, for
an answer from another pane adds `--until-message-from <its callsign>` (several, comma separated,
when any one of them may answer), and for a job it started in
the background adds `--until-exits <pid>`. Codex has nothing that starts a
turn when such a job ends, so Zeno ends the wait when the process exits and wakes Codex with a
message from `@zeno`; a wait declared without it ends after 10 minutes. It names
`--until-time <duration>` too, which has Zeno end the wait and wake the agent if the wait lasts
that long.
The line also says that waiting for a message or a person is just ending the turn, since an agent
that reads `waiting` is not idle and a `zeno pane wait --until idle` on it would not return; a
message wakes it either way. Zeno then holds off calling the pane done until a later turn ends without the agent declaring
it again, or until you prompt it.

## Context and model

Codex has no statusline command, but every hook is handed its transcript and its model. After each
tool call and when a turn ends, a hook reads the last token count from the transcript's final 64 KB
and reports the tokens the context holds and the window Codex gives, from which Zeno works out
how full the context is. That percent counts every token, where Codex's own "N% context left"
leaves out the first 12,000, so Zeno's reads a few points higher than Codex's. The window is the
one Codex reports, `model_context_window`, which Codex already shrinks by a few percent of headroom
below the model's raw window; Codex hands its hooks no other. It reports
in the background, so a slow daemon never holds
Codex up. When a turn ends, the hook also reports the reasoning effort the model ran at, from the
transcript's last `turn_context`: Codex hands its hooks the model but not the effort, and writes the
effort only as a turn starts, so the hook searches the whole transcript, once a turn rather than
after every tool call. It needs `jq`, which macOS ships in `/usr/bin` and a Linux devenv may not,
since it works the percent out of the transcript rather than reading one field. The hooks that
hand the model its messages (below) do not.

## Messages through hooks

The plugin's hooks hand the session its messages (`zeno docs msg`), as context the model reads:

- `PostToolUse` reports the tool call with `zeno-daemon report --read-messages at-work`, which on
  the same connection reads the agent's messages from each group holding one delivered at once. A
  sub-agent's call reads nothing. While these hooks have run in the last five minutes and the
  session is not idle, the daemon types nothing into its pane.
- `UserPromptSubmit` reads unread messages when a turn starts. If the wake carries a short message
  in the prompt itself, the daemon holds that group out of the hook read until Codex accepts the
  prompt. `PreToolUse` and `Stop` confirm acceptance by the turn ID sent by `UserPromptSubmit`.

Between turns Codex is rung by the doorbell, and the ring's turn is where these hooks hand over
what it was rung for. A hook's output reaches the model as `additionalContext`; exiting 2, as
Claude Code's hooks do, would replace the tool call's result instead. The report prints that JSON
itself (`--print-as context:PostToolUse`), so no other program stands between its print and Codex:
the daemon counts the messages read once the report has printed them.

## Codex's shared app-server

With its defaults, Codex 0.160 runs the commands and hooks of every session on the machine in one
`codex app-server` process. The first session starts it, every later one joins it, and it outlives
the first session, so everything it runs carries the first session's `$ZENO_PANE`. A hook's
report, or the model's `report --waiting`, would name the wrong pane, so Zeno refuses every
report that comes through it, and says why. It refuses `zeno msg` through it too, so the
hooks deliver no messages to a session in it.

`codex features disable daemon_auto_start`, which the install runs, makes each session run its own
commands and hooks again; `codex features enable daemon_auto_start` turns it back on. What needs
the app-server, such as `codex agents`, does not run without it. An app-server already running
still takes new sessions: `codex app-server daemon stop` ends it, and every session running in it,
which is why the install leaves it to you. `codex --no-daemon` keeps a single session out of it.
`docs/observations/codex-0.160.0.md` has what was measured.

## The sandbox

Codex's `workspace-write` and `read-only` sandboxes refuse a command connecting to a Unix socket,
the daemon's included. The hooks are not affected, but what the model runs is: its own `report
--waiting`, `zeno msg read` and `zeno msg post`, and `zeno window` and the `pane` verbs, all
fail with "Operation not permitted", which `zeno` reports as the sandbox refusing the socket.
With the plugin a sandboxed Codex is still handed what it is sent, since the hooks run
outside the sandbox, but it cannot answer. To let the model's own commands through, allow the
sandbox the network in `~/.codex/config.toml`:

```toml
[sandbox_workspace_write]
network_access = true
```

That lets every command the model runs reach the network, not only the daemon.

## A `codex exec` started from Codex's shell

A `codex exec` that Codex starts from its shell inherits `$ZENO_PANE`, and with the plugin
installed its own hooks report into that pane. Zeno refuses a report from an agent outside the
process group the pane's own agent runs in, and Codex's shell leaves that group: measured on
2026-10-05 with Codex 0.159.0 on macOS, where the shell is a group of its own, and 0.160.0 on
Linux, where each command runs under Codex's sandbox helper in a group of its own. So a nested
`codex exec`'s reports are refused. The helper is the codex binary under another name, and the
manifest names it, so the model's own `report --waiting` through it still counts as the pane's.
Start a nested one as `env -u ZENO_DAEMON codex exec ...` and its hooks do nothing at all.

## What was checked

Codex 0.154.0: the hooks in a session's `.codex/hooks.json`, a turn, an approval, Esc mid-turn and a
message queued at work, with what each hook fired; what a hook's output does; and how Codex counts
its context (`docs/observations/codex-0.154.0.md`). Codex 0.160.0: where its app-server runs a
session's commands and hooks, its dialogs before a session starts, and what it records for a
marketplace added through a symlink (`docs/observations/codex-0.160.0.md`). `./dev --codex` checks,
against whatever Codex is installed, that a pane with these hooks reads working and then idle from
them and reports its context, that a draft holds delivery, that a post after `/new` reaches the new
conversation without replay on resume, that a post reaches Codex at work, and that the plugin's
hooks hand a sandboxed Codex what it was sent.

The tier uses the installed default model. Set `ZENO_CODEX_MODEL` to run its probes with a
specific model, for example when choosing a faster model for these short scripted tasks.
