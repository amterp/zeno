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

Both borders start at column 0 in every screen recorded here. The first line of a draft follows the
caret. Later lines are indented by two columns, so a line of `────────` typed into a draft is too.

## What this decides for Muster

Claude's manifest takes only rules that start at column 0 for the prompt box's borders. It took rules
at any indentation before, so the divider was read as the box's lower border and the list of shells as
its contents. No prompt was found, and messages and queued compactions waited for one.

Text below the last rule at any indentation is still where a dialog is looked for, because plan mode's
approval dialog draws its rules indented by two columns (the "claude 2.1.288" plan cases).
