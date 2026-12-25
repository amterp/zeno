# Antigravity CLI 1.6.4

## A compaction runs the `PreInvocation` hook

`/compact` calls the model to write its summary, and Antigravity runs `PreInvocation` before that call as before any
other. The payload's `lastUserInput` is `/compact`, and the transcript already ends in that `USER_INPUT` step. A
`systemMessage` the hook injects becomes a step between that one and the `CHECKPOINT`, which then replaces it with the
rest of the conversation. No other model call follows, so the agent does nothing about the message.

`Stop` follows with `lastUserInput` of `/compact`, `fullyIdle` true and `terminationReason` `TERMINAL_CUSTOM_HOOK`.

Zeno's adapter counts what this hook prints as read, so it hands over no messages while `lastUserInput` is a `/compact`.

Not checked: a compaction Antigravity starts by itself in the middle of a turn, whose hook would carry the turn's own
`lastUserInput`.

## Recording

Captured on macOS / arm64 in a 110x40 PTY with `agy --model gemini-4-neon --effort low`. A workspace-local
`.agents/hooks.json` ran a script that saved each hook's stdin and the end of the transcript. The prompts were
`Reply with the single word ok.` and `/compact`. The daemon test replays
[the two hooks of the compaction](../../corpus/agy-1.6.4/reports.jsonl), with the conversation ID and paths replaced.
