# Antigravity CLI 1.5.31

The idle status line after one turn reported 29,558 input tokens in a 1,048,576-token window.
Both cache counts were zero. Muster reports 2.82% of the full window from these counts.
The same payload's `used_percentage` was 7.93%.

## Recording

Captured on macOS / arm64 in a 100x30 PTY with `agy --model gemini-4-hydrogen-low`.
In a scratch workspace, pass a session-only `--settings` file with `statusLine.command` set to
`extras/harnesses/agy/plugin/statusline.sh` by absolute path. Pass the wrapper a downstream command
that saves stdin to a new file on each invocation. Submit `Reply with exactly MUSTER-AGY-OK.` and
save an idle sample with `context_window.current_usage` and `context_window.context_window_size`.

The daemon test replays [the sample](../../corpus/agy-1.5.31/statusline.json). Workspace and transcript
paths, session and conversation IDs, the conversation title, email, plan tier, and quota values use
placeholders. The replacement conversation ID matches the test's start hook. The context
measurements are as recorded.
