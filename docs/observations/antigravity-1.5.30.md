# Antigravity CLI 1.5.30

How Antigravity draws pasted images and a turn's task list above its composer.

Measured 2026-12-14 on macOS / arm64, signed in, under a status line of the person's own, with
`tools/detection-capture.py --harness agy --only image` at 100x30 and 60x40 and a script built on it. Each path was
a bracketed paste. Nothing was submitted, so no turn ran. The transcript is `corpus/agy-1.5.30/image-paste.txt`, and
three of the screens are in `corpus/conformance/agent-detection-agy.json`.

## 1. A path in double quotes attaches the image

`"/scratch/a.png"` attached the PNG and left the composer empty. So did paths holding a space or an apostrophe.

Antigravity does not undo a backslash inside the quotes. A path with `\$` or `` \` `` stayed in the composer as text,
though the file existed, and so did the path of a missing file. Muster writes a backslash before `\`, `"`, `$` and
`` ` ``. It names the image files itself, so this matters only when the directory of the daemon's socket holds one of
those characters.

## 2. An attachment is drawn above the composer, which stays empty

The row directly above the composer says `▸ 📎 1 media attached (file, 75 B, image/png)  (ctrl+o to expand)`, or
`▸ 📎 2 media attached` for more. Ctrl+O turns it into a list with a row per image. At 60 columns the row is clipped
rather than wrapped. Ctrl+U clears the composer's text and keeps the attachments, and Backspace in an empty composer
keeps them too.

## 3. A turn can show its task count in the spinner

In a live pane on December 14, the spinner showed `1/8 steps · …` while Antigravity ran a command.
A row starting with `⎿` introduced the tasks, with checked, active and pending steps marked `✓`,
`●` and `○`. The list ended with `⋮ 2 more` just above the composer. The custom status line kept
the stock cancel hint off screen. Scrubbed and derived screens are in
`corpus/conformance/agent-detection-agy.json`.

## What this decides for Muster

Antigravity's manifest takes image pastes. It also reads an attachment as what the prompt holds. Otherwise Muster
would see an empty prompt, type a message's wake there, and send the person's image along with it.

Muster reads the spinner and its task list together, up to the composer's top border. The spinner must
start at the left edge, since Antigravity indents the model's reply.

## 4. At-work hook delivery, sub-agent IDs, and step size limits

Measured 2026-12-14 on macOS / arm64 with `agy --model gemini-4-neon --effort low` in an isolated
scratch daemon pane using a workspace-local `.agents/hooks.json`.

- **`PreInvocation`** fires before every model call in a turn: `invocationNum: 0` at turn start and
  when a sub-agent wakes the parent, then `1, 2, ...` after each tool round. Returning
  `{"injectSteps": [{"systemMessage": {"systemMessage": "<text>"}}]}` adds a `<SYSTEM_MESSAGE>`
  step to the trajectory immediately before the model call, and the model reads it in the same turn.
- **`PostToolUse`** fires per tool call and carries `"result"` on stdin in 1.5.30, but its strict
  protojson output accepts only `{"overwriteResult": "..."}`, which replaces the tool result rather
  than adding context.
- **Sub-agents:** During `invoke_subagent`, Antigravity runs the sub-agent's hooks with
  `ANTIGRAVITY_CONVERSATION_ID` set to the sub-agent's own `conversationId`, while
  `rootConversationId` holds the parent's ID. Main-conversation hooks have
  `conversationId == rootConversationId`. Checking `ANTIGRAVITY_CONVERSATION_ID` alone does not
  filter out sub-agents.
- **Step size cap (>64 KB):** Injecting a 73,267-byte `PreInvocation` `systemMessage` was truncated
  by Antigravity at about 48 KiB (48,907 bytes kept, `<truncated 24360 bytes>` appended). The model
  read the start codeword and never saw the end codeword.

### What this decides for Muster

- `extras/harnesses/agy/plugin/report.py` ignores any hook whose `rootConversationId` is a
  non-empty string differing from `conversationId`, keeping sub-agent hooks from consuming parent
  messages or clobbering session state while remaining compatible with 1.5.14 payloads that omit
  `rootConversationId`.
- `PreInvocation` calls `muster-daemon report --read-messages at-work` and emits non-empty stdout
  through `injectSteps` `systemMessage` (with `PreInvocation`'s hook timeout raised from 5 s to
  10 s in `hooks.json` so `report.py`'s 6 s subprocess timeout nests cleanly inside it).
- Because `report` counts printed messages read, `report.py` caps injected `systemMessage` text at
  40,000 UTF-8 bytes and appends a `muster msg log --group <group> --since <N>` footer parsed from
  the unescaped `--- <group> #<seq> | ` headers so the model always sees the recovery command.
