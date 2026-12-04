# Claude Code 2.1.336

Every hook in a turn carries the `prompt_id` of the prompt that started it, and a prompt that a
`UserPromptSubmit` hook blocks fires no hook after `UserPromptSubmit`. So a hook later in the turn
reporting the same id says the prompt was accepted, which the prompt hook alone cannot say: Claude
Code runs every `UserPromptSubmit` hook at once, so Muster's sees a prompt before another blocks it.

Recorded 2026-12-04 on macOS 26.4.1 / arm64, using Haiku 5.5, with no Muster daemon: a script drove
an interactive Claude Code in a PTY with settings holding only two kinds of hook, one logging each
event's JSON input and a second `UserPromptSubmit` hook that exits 2 for any prompt holding
`BLOCKME`. `corpus/claude-code-2.1.336/prompt-hooks.jsonl` is that session: one blocked prompt,
then one let through that ran `echo hi` with the Bash tool and stopped. Paths are replaced with
`$PROBE_ROOT`, `$USER_HOME` and `$PROBE_PROJECT`, and the input's `scratchpad_dir` is dropped.
`tests/daemon/harness_hooks.rs` plays it through the shipped hooks.

## 1. A blocked prompt fires nothing after its prompt hooks

The blocked prompt ran `UserPromptSubmit` with `prompt_id` `9b1be04e-...`, and no hook ran again
under that id: no `PreToolUse` and no `Stop`. Claude Code printed `UserPromptSubmit operation
blocked by hook` with the hook's stderr, and put the prompt's text back in its input box, where a
first run without clearing it had the next prompt typed after it. A `claude -p` run the same way
did the same, ending with `SessionEnd` and no `Stop`.

## 2. Every hook of a turn carries its prompt's id

The prompt let through ran `UserPromptSubmit`, `PreToolUse`, `PostToolUse` and `Stop`, all with
`prompt_id` `f9ae9a91-...`. `PreToolUse` ran before the Bash call, 1.5 s after the prompt hook.
`SessionStart` carried no `prompt_id`, and `SessionEnd` carried one matching neither prompt; in
`claude -p` it carried the last prompt's.

## 3. A prompt typed mid-turn is submitted under the running turn's id

`corpus/claude-code-2.1.336/mid-turn-prompt.jsonl` is a second session: a prompt whose turn ran
`sleep 6; echo one` and `echo two` with the Bash tool, and a second prompt typed 2 s after its
first `PreToolUse`, while the sleep ran. The second prompt ran `UserPromptSubmit` with the first's
`prompt_id`, `9eae972a-...`, and every later hook, `PostToolUse` and `Stop`, carried that id too.
So for a prompt typed into a running turn, no later hook can say whether a hook blocked it.
