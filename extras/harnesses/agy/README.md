# Antigravity adapter

Zeno reads the Antigravity CLI's screen from the `agy` detection manifest. The native plugin in
this directory reports turn boundaries, the conversation ID, and transcript provenance to the
daemon that owns the pane. The transcript path comes from the hook and appears in the pane API
once the daemon confirms the foreground sender, session ID, and working directory.
The status-line wrapper reports state, the conversation title, model, effort and context usage:
the tokens in the context and the model's whole window where agy's status line gives them, and
agy's own percent where it does not. Both use Python 3 on the machine running agy.

When a conversation new to the pane starts, and the daemon has taken the hook's report as the
pane's own, `report.py` adds what `"$ZENO_DAEMON" session-start` prints to the conversation, as
an `injectSteps` system message: the pane's callsign and the `zeno` verbs worth reaching for. A
sub-agent's start and a nested agy's get nothing. `ZENO_SESSION_START=off` turns it off.
`plugin/skills/zeno/` is the `zeno` skill, which agy loads with the plugin.

`zeno harness install agy` installs `plugin/` with agy's native plugin command; start a new agy
process to load it. By hand, that is:

    agy plugin validate --strict /path/to/extras/harnesses/agy/plugin
    agy plugin install /path/to/extras/harnesses/agy/plugin

agy keeps its own copy of the plugin. `zeno window` says when that copy differs from this
Zeno's, and `zeno harness refresh agy` installs it again, keeping whether it is enabled: the
helpers in `helpers/` do the checking and the reinstalling (`zeno docs adapters`).

Set `statusLine` through your configuration manager or in agy's settings. For a one-session test,
put the object below in a separate JSON file and pass that file with `agy --settings`.

```json
{
  "statusLine": {
    "command": "/path/to/extras/harnesses/agy/plugin/statusline.sh",
    "stack_with_default": true
  }
}
```

To wrap an enabled custom status line, pass its entire command as one shell argument. Keep its
existing padding and `stack_with_default` setting. Its command gets exactly the same JSON on
stdin and its output is the line agy displays.

For example, a settings manager that currently sets `command` to `~/bin/my-line --compact` can set
it to `/path/to/extras/harnesses/agy/plugin/statusline.sh '~/bin/my-line --compact'`. Preserve `enabled: false` for
a disabled line. If you enable reporting later, omit the old command to keep that line disabled
and set `stack_with_default: true` so agy still draws its built-in status line.

The wrapper keeps daemon I/O off the status command's output path and suppresses repeated samples.
Context and title samples count once a hook identifies their conversation. On an explicit resume,
the next invocation identifies the conversation to the adapter. After a fully idle Stop, the
status line reports facts until the next invocation. When Escape or a background task leaves a
turn without a fully idle Stop, an idle sample can still report the turn's end. The wrapper
uses agy's shell command semantics, and reporting is quiet outside a foreground Zeno pane.

After `/clear`, the first hook for the new conversation confirms the clear and retires the old
transcript provenance. A resumed pane gets fresh provenance on its next invocation. The
manifest lets Zeno issue `/compact`. A hook reports a compaction, typed or automatic, once the
transcript records it. Context usage is then left out until the status line gives a new figure,
because Antigravity goes on giving the old one until its next turn ends.

On every main-conversation `PreInvocation`, the hook also passes `--read-messages at-work` to
`report` and injects any unread `--now` messages into the turn through Antigravity's `injectSteps`
`systemMessage` response. Sub-agent hooks (whose `rootConversationId` differs from
`conversationId`) are ignored so sub-agents neither consume the parent's messages nor alter its
session state. The hook also runs for the model call of a `/compact`, where it hands over nothing: the
compaction would replace the messages with its summary. They stay unread, and the agent is woken for
them once it is idle. Messages longer than 40,000 UTF-8 bytes are capped safely below Antigravity's ~48 KiB
step limit with a `zeno msg log --group <group> --since <N>` footer pointing at the full entries.

[Antigravity plugin reference](https://antigravity.google/docs/plugins?tab=cli) ·
[Antigravity status-line settings](https://antigravity.google/docs/cli/statusline/)
