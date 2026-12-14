# OpenCode 1.19.6

What OpenCode does with an image's path pasted into its prompt box, which is what Muster pastes when Ctrl+V carries an
image to a pane on another machine.

Measured 2026-12-14 on macOS / arm64, with `tools/detection-capture.py --harness opencode --only image` at 100x30. No
credential was in the environment, and its data, config, state and cache folders were in scratch. Each path was a
bracketed paste. Nothing was submitted, so no turn ran. The transcript is `corpus/opencode-1.19.6/image-paste.txt`.

## A path in double quotes attaches the image

`"/scratch/shot.png"` put `[Image 1]` in the prompt box. A second path, holding spaces, an apostrophe, `\$` and
`` \` ``, put `[Image 2]` after it, so OpenCode undoes the backslashes Muster writes. The path of a missing file stayed
as text. The source at v1.19.6 says the same: `pastedFilepath` in `packages/tui/src/component/prompt/index.tsx` strips
the quotes and the backslashes.

The box takes the image whichever model is chosen. Whether a model can read it is that model's affair, and was not
tried.

## What this decides for Muster

OpenCode's manifest takes image pastes. `[Image 1]` is in the prompt box, so Muster already reads it as a draft and
types nothing there until it is sent.

## At-work hook delivery (`tool.execute.after`)

Measured 2026-12-14 on macOS / arm64 with `opencode/big-pickle`, scratch XDG directories, and no
credentials in the environment.

- **`tool.execute.after(input, output)`** fires after every completed tool call, before the tool
  part finishes and before the next model call. `input` carries `{ tool, sessionID, callID, args }`
  and `output` carries `{ title, metadata, output, attachments }` where `output.output` is a string.
  Appending text to `output.output` persists into the completed tool part and reaches the model in
  the same turn.
- A `bash` command that exits non-zero (`exit 1`) still completes as a tool and fires
  `tool.execute.after`. A tool that throws (`read` on a missing path, `status: "error"`) skips
  `tool.execute.after`; any unread message stays unread until the next completed tool call or the
  idle doorbell. An Esc abort publishes `session.idle` first and still fires `tool.execute.after`
  for the aborted tool afterward, so the plugin must skip reads once `seen.state === "idle"` or
  aborted tools would mark posts read with no turn running. `experimental.chat.messages.transform`
  runs before every model call (including after errored tools), but it is experimental and
  transforms only the transient per-request message array rather than persisting into the session.
- **Sub-agents:** Running the `task` tool starts a child session (`session.created` with
  `info.parentID`). Tool calls inside the sub-agent pass the child's `sessionID` to
  `tool.execute.after`, while the parent's `task` tool completion passes the parent's `sessionID`.
- **Large outputs (>64 KB):** Appending a 73,243-byte message (73,274 bytes total `output.output`)
  reached the model whole in the same turn with no truncation; the model quoted codewords at both
  the start and the end of the message.

### What this decides for Muster

`extras/harnesses/opencode/plugin/muster.js` runs `muster-daemon report --agent opencode
--read-messages at-work` in `tool.execute.after` for the top-level session only (ignoring
sub-agents, unrelated sessions, and non-string outputs) and appends non-empty stdout to
`output.output`. While a permission prompt is open (`seen.permissions.size > 0`), it omits
`--state working` so a parallel tool finishing never overwrites `blocked`.
