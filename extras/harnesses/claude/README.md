# Claude Code, telling Zeno about itself

Claude Code configuration that reports what a session is doing to the Zeno daemon that owns its
pane. The hooks report whether it is working, waiting on you or idle, and how many sub-agents it
runs. The statusline reports how full its context window is, which model it runs and at what effort,
and what it has cost. The daemon keeps all of it on the pane's record, so it outlasts the app and
arrives from a devenv the same as from this machine.

Everything here calls `"$ZENO_DAEMON" report`, which every Zeno pane can reach:
`$ZENO_DAEMON` is the daemon's own executable, and `$ZENO_DAEMON_SOCKET` says where it
listens. Outside a Zeno pane neither is set, and nothing here does anything.

## The hooks: working, waiting on you, idle, and sub-agents

`zeno harness install claude-code` installs them as a Claude Code plugin, from the adapters
the running Zeno carries, and prints the statusline step below. By hand, from this checkout:

```sh
claude plugin marketplace add /path/to/zeno/extras/harnesses/claude
claude plugin install zeno@zeno
```

Or merge the `hooks` in `plugin/hooks/hooks.json` into `~/.claude/settings.json`, or a project's
`.claude/settings.json`, beside any hooks already there; the plugin's file is in the settings
format. Claude Code sets `${CLAUDE_PLUGIN_ROOT}` only for a plugin's hooks, so in settings replace
it, in the `PostCompact` hook, with the path of this directory's `plugin/`:
`/path/to/zeno/extras/harnesses/claude/plugin`.

Each hook reports the state its event means, and that state outranks what Zeno reads off
Claude Code's screen, so a Claude Code update that changes its screen does not change what Zeno
shows:

| Event | State |
|---|---|
| `UserPromptSubmit`, `PostToolUse`, `PostToolUseFailure` | working |
| `PermissionRequest`, and `Notification` for a permission prompt or a question | waiting on you |
| `Stop`, `StopFailure` | idle |

A sub-agent's tool calls run the same hooks as the session's own, with an `agent_id` at the top
of the input, which `report --unless /agent_id` checks: a call whose own input or result holds
that text is still the session's. `PostToolUse` and `PostToolUseFailure` report nothing for a
sub-agent's calls: a call a sub-agent makes
says nothing about whether the session is working, and a background sub-agent keeps making them
after the session's `Stop`, when the session shows `Waiting for 1 background agent` and takes
input. A sub-agent's `PermissionRequest` still reports waiting on you, since somebody has to
answer it.

A working report expires after ten seconds without terminal output. Pressing Esc mid-turn can end
the turn without firing a hook. Once Zeno has seen Claude Code's terminal progress bar run and
clear, ten seconds at an empty prompt with nothing above it changing can also end the report. This
requires the screen rules to have read the agent working at least once. If terminal progress is
disabled, the screen-based fallback requires quiet output. A stalled stream can look idle in a
narrow pane while its status line keeps updating (`docs/observations/claude-code-2.1.347.md`,
section 2). The working report is also set aside while Zeno's
screen rules read a permission prompt that was up before it came, or has been for two seconds, since one sub-agent's tool calls go
on reporting working while another's prompt waits on you. Waiting on you or idle is let go once
Zeno's screen rules, having read it the same way, read something else for two seconds: Esc or
No at a permission prompt fires no hook either. If the rules never read it that way, it is let go
once the screen has moved for three seconds running: an approved tool fires no hook until it
finishes, and a background task can keep the screen busy after `Stop`. Waiting on you that the
rules do not read yet counts only once the screen has sat still for a second: `PermissionRequest`
fires while the spinner still runs, before its prompt draws or when none will. Return or Esc at a
prompt that reads waiting on you reads working until the screen shows what came of it, so the
waiting on you it answered is not read a moment after. `SubagentStart` and `SubagentStop`
count sub-agents.

`SessionStart` forgets the last session's facts when a new one starts or `/clear` runs. It also
reports the session's id for reopening a closed pane or resuming after a daemon restart or reboot
(`docs/configuration.md`, `resume_agents`). The main session's `Stop` hook reports the id again
at the end of a turn, so Zeno can still resume the session if it missed the startup report.
Both reports read the id from the hook input. If the startup report fails, the session continues.
Run Claude Code with `--debug` to see the report's error and exit status in its debug log.

`PreCompact` reports the start of a manual or automatic compaction. If Claude Code compacts while
idle before its prompt cache expires, Zeno treats the compaction as a chore. A helper's parent
then receives no notice that the helper went idle without posting. An automatic compaction during
a turn leaves that turn working. A typed `/compact` runs no `Stop` hook. Its `PostCompact` report
ends an old working report even if the status line keeps repainting. If a queued prompt has
already started a turn, that turn's working report stays in force.

`SessionStart`'s `source` and `PostCompact` tell Zeno the agent's context was cleared or compacted,
which the API gives a client on the pane (`zeno docs api`). `PreCompact` and `PostCompact` also
fire for a sub-agent's compaction. Claude Code 2.1.323 passes the sub-agent's `agent_id` to them,
and both hooks report nothing for such input, as `PostToolUse` does. Before that version nothing
in the input said so, so the `PostCompact` hook, `hooks/compacted.sh`, also runs asynchronously and
reports only once the session's own transcript records a compaction, which takes up to five
seconds to give up (`docs/observations/claude-code-2.1.319.md`). It names the compaction by its
boundary record's id, so the daemon counts it once when a sub-agent's hook finds it too.

When Claude Code starts a session, `/clear` empties one or a compaction ends, another `SessionStart`
hook runs `"$ZENO_DAEMON" session-start`, which adds the pane's callsign and the `zeno` verbs worth
reaching for to the context. The daemon prints the text, so it matches the Zeno running the pane.
`ZENO_SESSION_START=off` turns it off. `skills/zeno/` is the `zeno` skill, which Claude Code loads with
the plugin.

In a Zeno pane, `SessionStart` also adds one line to the session's context: when Claude Code ends
a turn to wait on work it started, it first runs `"$ZENO_DAEMON" report --waiting "<what>"`,
and for an answer from another pane adds `--until-message-from <its callsign>` (several, comma
separated, when any one of them may answer), since a wait without it outlives the answer for up to
10 minutes. It names `--until-time <duration>` too, which has Zeno end the wait and wake the
agent if the wait lasts that long.
The line also says that waiting for a message or a person is just ending the turn, since an agent
that reads `waiting` is not idle and a `zeno pane wait --until idle` on it would not return; a
message wakes it either way. Zeno then holds off calling the pane done until a later turn ends without the agent declaring
it again, or until you prompt it: `UserPromptSubmit` reports an empty wait. A prompt Zeno gives
it, a message's wake or a compaction, does not count, and a wait carried through one lasts 10
minutes at most. An agent that forgets reads as done, as before. One that waits on something
that never wakes it reads as waiting until it is next prompted. A turn ends at each `Stop`, so a `Stop` hook of your own that makes the agent
keep going (one that runs the tests before it lets it stop, say) ends the wait at the second
`Stop`, and the pane reads done while the agent waits.

A second `UserPromptSubmit` hook hands Zeno each prompt Claude Code submits, with Claude Code's
id for it, and `PreToolUse` and `Stop` hand it the id of the prompt whose turn is running. When
Zeno wakes the agent for one short message, it types the message into the wake itself
(`director wrote: "Take the lexer."`) and counts it read only once a submitted prompt holding that
wake is followed by a tool call or a `Stop` with the same id, never because the prompt went empty
after Return. A submission alone is not enough: Claude Code runs every `UserPromptSubmit` hook at
once, and another hook of yours may block the prompt, which then fires no `PreToolUse` and no
`Stop`. `PreToolUse` runs before its tool does, so an agent that answers with `zeno msg post` in
that turn finds the message already read. Zeno carries a message only in a pane where these hooks
have reported an accepted prompt since the agent started there; anywhere else every wake names
`zeno msg read`, as before. Zeno matches the prompt against the wake it typed and then drops
it, without logging it or writing it down. The prompt's hook is separate from the one that reports
working, so a prompt over 1 MiB, which it cannot report, costs only the carried message's read.
`PreToolUse` starts one report for each tool call, a sub-agent's included. A wake typed into a
running turn carries no message, since Claude Code reports a prompt typed
mid-turn under the running turn's id.

A `claude -p` that Claude Code starts from its Bash tool inherits `$ZENO_PANE`, and with the
plugin installed at user level its hooks report into the outer session's pane. Zeno refuses
those reports: the Bash tool runs it in a process group of its own, and Zeno takes a report only
from processes in the group the pane's own agent runs in (`zeno docs limits`). One it cannot
tell apart, such as a nested session started some other way in the same group, is still taken;
`env -u ZENO_DAEMON claude -p ...` keeps its hooks quiet either way.

A plugin cannot set a statusline, so that is a step of its own either way.

## The statusline: context, model, cost and the session's name

Claude Code runs its statusline command after every message, with the session's state as JSON on
stdin. `statusline.sh` reads the tokens in the context and the size of the model's whole window,
the model and its effort, the cost and the session's name from that JSON, reports them in the
background, and then draws your statusline. Zeno's percent is of the whole window, so it reads
lower than Claude Code's own `used_percentage`, which counts against the smaller window Claude
Code compacts at by itself. Put your own command after it:

```json
{
  "statusLine": {
    "type": "command",
    "refreshInterval": 2,
    "command": "/path/to/zeno/extras/harnesses/claude/plugin/statusline.sh ~/.claude/statusline.sh"
  }
}
```

The session's name is what renames the pane when you `/rename` the session. A rename does not run
the statusline, so `refreshInterval` is what brings the new name to the pane within seconds;
without it, the pane takes it at the session's next message. Renaming the pane renames the
session either way (`zeno docs harnesses`).

The adapter checks Claude Code's title records to identify a name you chose with `/rename`.
Clients that hide automatic session titles can still show names you chose.

It also sends the session's id, as the session the context and cost belong to. `/clear` starts a
session with a new id whose JSON holds no context until its first message, so the pane forgets
the last session's context and cost rather than keeping them. That id does not change what
`zeno pane restart` resumes, which is the session the plugin's SessionStart hook reports.

Your command gets the same JSON on stdin it always did. The report uses standard shell tools
such as `awk` and `tail`. With nothing after it, `statusline.sh` draws the model and how full the
context is. That needs `jq`, which macOS ships in `/usr/bin` and a Linux devenv may not.

## Messages through hooks

The plugin's `PostToolUse` and `PostToolUseFailure` hooks hand the session its messages while it
works (`zeno docs msg`). Their report runs `zeno-daemon report --read-messages at-work`, which
on the same connection reads the agent's messages from each group holding one delivered at once,
and the hook prints them as JSON `additionalContext`, which Claude Code hands the model beside the
tool's result. Claude Code cuts `additionalContext` to a preview past 10,000 characters, so the
hook writes a longer batch to stderr with exit 2 instead. The model gets all of that, and Claude
Code shows it as a hook error. A sub-agent's call reads nothing, leaving the messages for the main
agent. A group whose unread posts all wait for idle stays unread, and the daemon rings the session
for it once its turn ends.

While those hooks have run in the last five minutes and the session is not idle, the daemon types
nothing into its pane. A session that makes no tool call for five minutes is rung at work for a
post delivered at once, as a session without the plugin is.

## What was checked

Claude Code 2.1.283, in a pane of a daemon, with both pieces installed: the model and cost arrived
with the first statusline, the context used with the first message, and the sub-agent count rose
to one when a sub-agent started and fell back to none when it stopped. With the hooks loaded as a
plugin, a turn read working and then idle from the hooks alone. `./dev --claude-code` checks that
last part against whatever Claude Code is installed, and that a `Stop` hook marked `asyncRewake`
still wakes an idle session and a `PostToolUse` hook's `additionalContext` and its stderr both
still reach the model.
