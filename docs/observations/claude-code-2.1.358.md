# What Claude Code 2.1.358 does

Measured on macOS arm64 against the Claude Code installed there. The transcripts are in
`corpus/claude-code-2.1.358/`.

## 1. A hook's long `additionalContext` is cut to a preview, and its stderr is not

A `PostToolUse` or `PostToolUseFailure` hook that printed about 21,000 characters of
`hookSpecificOutput.additionalContext` and exited 0 gave the model a preview of the first 2 KB and
the path of a file holding the rest, which the model did not open. The same text on stderr with exit 2
reached the model whole, plain or as that JSON, and the model read words from its middle and its
end correctly in both forms (`long-hook-output.txt`). Claude Code's hooks reference puts the limit
on `additionalContext` at 10,000 characters and names no limit for stderr.

Claude Code draws exit 2 in the session as a hook error, in red, though the model takes it as
feedback. `additionalContext` draws no error.

## 2. A browser login waits at a screen with no prompt box

Choosing a Claude account at a fresh install's login method picker draws "Opening browser to sign
in…" for about three seconds, then the sign-in URL over "Paste code here if prompted", and stays
there until the login finishes or Esc is pressed (`browser-sign-in.txt`). The screen draws no horizontal
rule, sets no window title and ends in "esc to go back". At 50 columns its first sentence and the URL
wrap.

The same choice in a session's `/login` menu draws both screens under the menu's `▔` border and its
"Login" title, and ends in "esc to cancel".

## 3. In a narrow pane its dialogs wrap their footers, and the question form leaves hints out

Recorded with `tools/detection-capture.py --size` at 20 to 42 columns and 50 rows; the screens are the
"in a N-column pane" cases for this version in `corpus/conformance/agent-detection-recorded.json`.

The folder trust dialog, the bypass permissions warning and plan mode's dialog end in "enter to
confirm · esc to cancel", which wraps between any two words: at 24 columns, "to cancel" is on a row of
its own. The security notes, the login method picker and the `/login` menu each take more than 20 rows at
20 columns, so their first words are far above their last.

The form of the AskUserQuestion tool never wraps its footer. It leaves hints out: at 100 columns the
footer says how to select, navigate and cancel, at 42 it is "enter to select · esc to cancel", and at 28
only "esc to cancel". Its first row under the horizontal rule is "Ask · " and the question's header
at each width.

## 4. Its own menus close with "esc to close", or with the key the person bound

Recorded with `tools/detection-capture.py --harness claude-menus --size` at 20, 28, 40 and 100 columns and 50
rows, with a config of its own and no credentials. The corpus holds the screens at 20, 28 and 100
columns.

`/hooks`, `/mcp` and `/memory` draw a `▔` border where earlier versions drew a horizontal rule, and end in
"esc to close" where those said "esc to cancel". A hook opened from `/hooks` ends in "esc to go back". The
titles are "Hooks", "Command hook", "MCP servers" and "Memory". This is so at every width. A narrow
pane leaves out the navigation hints and wraps the footer.

The footer names the key bound to `confirm:no` in `keybindings.json`. Recorded with a person's own
bindings, which bind `n` too, the same menus said "n to close" and "n to go back".
