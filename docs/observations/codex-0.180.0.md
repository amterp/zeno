# Codex 0.180.0

How the dialogs Codex shows before a session, and the pickers it opens from its composer, are drawn in a
narrow pane, and a sign-in screen whose words changed.

Measured on macOS arm64 with codex-cli 0.180.0, in pseudo-terminals 20 to 32 columns wide and 50 rows
tall, and the sign-in screen at 100x30 as well. The screens are the "codex 0.180.0" cases in
`corpus/conformance/agent-detection-recorded.json`, recorded by `tools/detection-capture.py --size` with
`--harness codex-startup`, `codex-update`, `codex-signin` and `codex-pickers`.

## 1. Titles, options and footers wrap, and one title is clipped

Each dialog wraps its title, its options and its footer between words. At 24 columns the hooks review
ends in "enter confirm · esc" with "skip" on the next row, and its second option is "Trust all and" over
"continue". At 20 the footer breaks after the "·". At 20 columns the folder trust question
and what is under it take 23 rows, and so does the sign-in screen.

The hooks review's title does not wrap. At 20 columns it is clipped to "Hooks need revie".

`/new`'s question about the worktree and the `/model` and `/permissions` pickers share one footer, "enter
select · esc back", which wraps the same way.

## 2. The sign-in screen no longer offers an API key

Its third option is "Sign in another way", described as "Use an API key or another provider", at every
width. 0.160.0 called it "Provide your own API key".
