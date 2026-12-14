# Claude Code 2.1.346

Where Claude Code 2.1.346 draws horizontal rules that are not borders of its prompt box. One of them,
in the status line, held every wake for an idle pane.

Seen 2026-12-14 on macOS, in 103-column Muster panes. The transcript is
`corpus/claude-code-2.1.346/status-line-rule.txt`, saved with `muster pane capture`, so it is the
screen a pane held and not the bytes Claude Code wrote. The screens are the "claude 2.1.346" cases in
`corpus/conformance/agent-prompt.json` and `corpus/conformance/agent-detection-recorded.json`.

## 1. A mod can draw a rule in the status line, under the prompt box

A Claude Code plugin can wrap the status line and draw rows of its own there. The plugin recorded here
lists the running background shells with a divider of `─` under them. Claude Code draws the whole
status line, the divider included, two columns in from the left edge.

## 2. The prompt box's borders start at the left edge, and a draft's later lines do not

Both borders start at column 0 in the 103-column screens. The first line of a draft follows the
caret. Later lines are indented by two columns, so a line of `────────` typed into a draft is too.

## 3. At 24 columns a session title can leave just one rule character

In a headless terminal 24 columns wide, a long session title rendered as
` Example session has … ─` immediately above the caret. The bottom rule still spanned the full
width. The narrow empty prompt and wrapped draft are in `corpus/conformance/agent-prompt.json`.

## 4. Shell mode draws an exclamation mark at the left edge

At 24 and 100 columns, pressing `!` in the chat composer replaced `❯` with `!` and changed
the footer to `! for shell mode`. The borders stayed in place with the shell box empty and with
a command typed into it. Manual, accept-edits and plan modes kept the chat caret, as did the slash
menu. The shell screens in the prompt corpus were captured without submitting a command.

## 5. Plan mode asks a different question when no plan was written

Asked to call ExitPlanMode having written no plan, Haiku 5.5 got a dialog headed `Exit plan mode?`
with `Claude wants to exit plan mode` over a `Yes` and a `No`, and the footer
`enter to confirm · esc to cancel`. With a plan written, the dialog asks `Would you like to proceed?`.
Both were drawn in the same version, so the question says whether there is a plan and not which Claude
Code drew it. At 2.1.288 the second one began `Claude has written up a plan and is ready to execute.`,
which wrapped in a 66-column pane; without it the question fits on one line there.

## 6. SIGTERM ends a session in about a second, and can take ten

Each session ran one short turn on Haiku and was sent SIGTERM at its process group up to three seconds
after the turn ended, on a 10-core Mac.

| Sessions | Trials | Time until the group was empty |
| --- | --- | --- |
| One at a time | 14 | 0.5 to 1.4 s |
| Five at once, at background priority | 20 | 1.7 to 10.0 s, three of them over 5 s |

Claude Code's own process was what was still running each time, not a child it left. In a trial
that took 7.5 s, its debug log has one gap of 4.7 s, just before it saves `~/.claude.json`, which every
session shares. The same log, while that session started, has a save refused with `Lock file is already
being held`, so waiting for the lock is the likely cause and was not proved.

## What this decides for Muster

Claude's manifest looks for the bottom rule at column 0. A rule in the status line used to count as
the lower border, leaving messages and queued compactions waiting for the prompt. The row directly
above the chat or shell marker can be a rule starting at column 0 or a clipped session title ending
in one rule character. A line elsewhere in the transcript or in the draft can have the same shape.

The shell marker locates the box so state rules can still read above it. A wake or compaction
requires the chat caret at the left edge. A caret indented in a wrapped shell command is draft text.

Text below the last rule at any indentation is still where a dialog is looked for, because plan mode's
approval dialog draws its rules indented by two columns (the "claude 2.1.288" plan cases).

The dialog with no plan is read blocked by the rule for any dialog that ends in
`enter to confirm · esc to cancel`, so it needs no rule of its own.

A restart waits 15 seconds for the agent to end before killing it. It waited 5, which would have killed
three of those twenty sessions while they were still shutting down.
