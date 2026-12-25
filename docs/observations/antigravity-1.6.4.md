# Antigravity CLI 1.6.4

## A compaction runs the `PreInvocation` hook

`/compact` calls the model to write its summary, and Antigravity runs `PreInvocation` before that call as before any
other. The payload's `lastUserInput` is `/compact`, and the transcript already ends in that `USER_INPUT` step. A
`systemMessage` the hook injects becomes a step between that one and the `CHECKPOINT`, which then replaces it with the
rest of the conversation. No other model call follows, so the agent does nothing about the message.

`Stop` follows with `lastUserInput` of `/compact`, `fullyIdle` true and `terminationReason` `TERMINAL_CUSTOM_HOOK`.

Zeno's adapter counts what this hook prints as read, so it hands over no messages while `lastUserInput` is a `/compact`.

## A compaction Antigravity starts by itself can keep the message before it

The transcripts of real use on one Mac, from 14 August to 14 December 2026 and several versions, hold 26 compactions
that no `/compact` asked for. They are private, so the corpus does not hold them. In all of them the same turn goes on: the step after the `CHECKPOINT` is the model's,
taking up the work again. After a typed `/compact` none follows.

In six, a `SYSTEM_MESSAGE` step, the kind a hook's `systemMessage` becomes, is the last one before the `CHECKPOINT`. Two
show what became of it. One such message said that a background task had exited with code 0, and arrived
in the second the compaction began; the summary gives that task and its exit code. Another said that a task was still
running, and the agent's next step was to look at that task. What became of the other four is not recorded here.

So a message handed over just before such a compaction can reach the agent through the summary, and Zeno's adapter still
hands messages over there. None of the six was one of Zeno's, and whether `PreInvocation` runs for the call that writes
the summary was not recorded.

## Recording

Captured on macOS / arm64 in a 110x40 PTY with `agy --model gemini-4-neon --effort low`. A workspace-local
`.agents/hooks.json` ran a script that saved each hook's stdin and the end of the transcript. The prompts were
`Reply with the single word ok.` and `/compact`. The daemon test replays
[the two hooks of the compaction](../../corpus/agy-1.6.4/reports.jsonl), with the conversation ID and paths replaced.
