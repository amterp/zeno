# OpenCode 1.19.6

What OpenCode does with an image's path pasted into its prompt box, which is what Muster pastes when Ctrl+V carries an
image to a pane on another machine.

Measured 2026-12-14 on macOS / arm64, with `tools/detection-capture.py --harness opencode --only image` at 100x30. No
credential was in the environment, and its data, config, state and cache folders were in scratch. Each path was a
bracketed paste. Nothing was submitted, so no turn ran. The transcript is `corpus/opencode-1.19.6/image-paste.txt`.

## A path in double quotes attaches the image

`"/scratch/shot.png"` put `[Image 1]` in the prompt box. A second path, holding spaces, an apostrophe, `\$` and
`` \` ``, put `[Image 2]` after it, so OpenCode undoes the backslashes Muster writes. The path of a missing file stayed
as text. The source at v1.19.6 says the same: `pastedFilepath` in `packages/tui/src/component/prompt/index.tsx` strips
the quotes and the backslashes.

The box takes the image whichever model is chosen. Whether a model can read it is that model's affair, and was not
tried.

## What this decides for Muster

OpenCode's manifest takes image pastes. `[Image 1]` is in the prompt box, so Muster already reads it as a draft and
types nothing there until it is sent.
