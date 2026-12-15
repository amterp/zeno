# Claude Code 2.1.347

Progress `4;3` does not say that Claude Code's turn is running. It also stays up while a background
agent or a workflow works after the turn that started it has ended, and then nothing on screen may say
why. So no rule reads `4;3` as working.

Recorded 2026-12-14 on macOS in one session on Haiku 5.5. `corpus/claude-code-2.1.347/progress.txt`
has the progress and the row above the prompt through every moment below, sampled four times a second
with `muster pane capture`. Whole screens are the "claude 2.1.347" cases in
`corpus/conformance/agent-prompt.json` and `corpus/conformance/agent-detection-recorded.json`.

## 1. Progress stays at 4;3 while a background agent or workflow runs

When a turn that started a background agent ends, Claude Code draws `✻ Waiting for 1 background agent to
finish` above the prompt and keeps its progress at `4;3` until the agent is done. For a workflow the
line reads `✻ Waiting for 1 dynamic workflow to finish`.

At 34 columns, Claude Code wrapped `to finish` onto an indented row. When `ctrl+y to paste deleted
text` appeared, Claude Code drew the hint on its own row between the waiting line and the composer.
The three screens are in `corpus/claude-code-2.1.347/waiting-workflow.txt`, `waiting-wrapped.txt`,
and `waiting-with-hint.txt`.

The line can be missing. A background shell ended while an agent was still at work, which started a
short turn of its own. After that turn, no `Waiting for` line was drawn for the 37 seconds until the
agent finished, with `4;3` up and the prompt taking input. The same happened with a workflow, for 7
seconds. After a turn somebody typed, the line did come back.

A background shell does not hold the progress: it went to `4;0` as the turn ended.

Everything else that ends or pauses a turn cleared `4;3` within half a second: its normal end, Esc
while streaming text, Esc during a Bash call, a permission dialog, a question, and the end of a
`/compact`. Menus opened from an idle prompt never raised it, where 2.1.283 and 2.1.299 did.

## 2. Nothing but progress says Claude is streaming text while a draft is typed

While it streams text, Claude Code draws no spinner. `esc to interrupt` in the footer still says it is
at work, until somebody types: a draft takes those words away. For 6.4 seconds of one answer the screen
held growing text, a draft in the prompt and no sign of work, and Muster's rules read it idle.

With a draft typed, the idle prompt of section 1 looks the same: text above the prompt, no spinner and
`4;3`. A rule reading that as working would put every Claude whose background agent outlives its turn
at work until the agent is done, and messages for it would wait that long.

The rows above the prompt changed in every sample of that stream but one, at most half a second apart.

## 3. The title carries no mark

In these panes the title was the session's name alone, at work and idle. Earlier versions put a spinner or `✳` before it
(2.1.288). The rules that read those marks matched nothing here, which is why a stream with a draft now
reads idle: at 2.1.288 the title said it was working.

## 4. The spinner's row has two more shapes

- `✻ Perusing… (7s)`: the timer with nothing after it. It is all a 24-column pane has room for, and was
  drawn at 140 columns too. At 24 columns the footer is cut before `esc to interrupt`, so this row is
  all that says Claude is working.
- `· Bootstrapping… (running PostToolUse hook · 26s · ↓ 148 tokens)`: while a hook runs, its event
  comes before the timer.

## What this decides for Muster

Claude Code streaming text with a draft in its prompt still reads idle by the screen rules. The working
report from Muster's hooks outranks them, so this shows only in a pane without the hooks. The draft
itself keeps a message from being typed into the prompt.

`4;3` does say that the turn may still be running. So while it is up, Muster does not take an empty
prompt with nothing moving above it as the end of a working report. If no hook reported the end of a
turn whose background agent goes on, the report stays until that agent is done.

Both spinner shapes in section 4 read working.
