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

The survey can also stay drawn while a later turn runs, with the turn's spinner on the row above it
and no composer. With a status line of the person's own there is no `esc to cancel` row either, so
the spinner is the only sign of work. Muster reads that pane as working, and as blocked again once
the turn ends with the survey still drawn.

A turn that runs out of quota ends with `⚠ Individual quota reached.` in the transcript, sometimes above the survey.
That line stays after the quota resets, so on its own it does not block the pane.

## Compaction

Compacting adds a record to the conversation's transcript: `"type":"CHECKPOINT"`, `"status":"DONE"`, with content
that starts `# Resuming from a compaction`. Transcripts of real use hold one for typed and for automatic compactions.
After a typed `/compact`, the record was there when `Stop` ran, whose payload gives the transcript's path. `Stop` still
gives `TERMINAL_CUSTOM_HOOK`, as it does for a hook that ends a turn, so Muster goes by the record.

The status line's `used_percentage` kept its value from before the compaction until the next turn had ended, through
that turn's first samples.
