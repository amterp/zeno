# Antigravity CLI 1.5.27

What differs from [1.5.14](antigravity-1.5.14.md) and [1.5.26](antigravity-1.5.26.md), seen at 80×24 on macOS under a
status line of the person's own. The screens are in `corpus/conformance/agent-detection-agy.json`, with account and
workspace details cut out.

## Background tasks

A custom status line replaces the row that ends in `1 task(s) · /tasks`. The panel between the composer and the status
line is still drawn, with a row per task such as `  ● [21:09:35] sleep 60 running`. Muster reads either as a wait on
the background tasks. The hooks and status line report such a turn as 1.5.14's do.

## Feedback survey

After a turn, Antigravity can draw `How's the CLI experience so far?` with `[1] Good  [2] Fine  [3] Bad  [0] Skip`
where its composer was. The recorded screens, from 4 and 6 December and earlier versions, show no composer until it is
answered. Its rows have one space of indent, where the model's text has two. Muster reads it as blocked.

A turn that runs out of quota ends with `⚠ Individual quota reached.` in the transcript, sometimes above the survey.
That line stays after the quota resets, so on its own it does not block the pane.
