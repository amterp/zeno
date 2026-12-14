# Antigravity CLI 1.5.30

How Antigravity draws pasted images and a turn's task list above its composer.

Measured 2026-12-14 on macOS / arm64, signed in, under a status line of the person's own, with
`tools/detection-capture.py --harness agy --only image` at 100x30 and 60x40 and a script built on it. Each path was
a bracketed paste. Nothing was submitted, so no turn ran. The transcript is `corpus/agy-1.5.30/image-paste.txt`, and
three of the screens are in `corpus/conformance/agent-detection-agy.json`.

## 1. A path in double quotes attaches the image

`"/scratch/a.png"` attached the PNG and left the composer empty. So did paths holding a space or an apostrophe.

Antigravity does not undo a backslash inside the quotes. A path with `\$` or `` \` `` stayed in the composer as text,
though the file existed, and so did the path of a missing file. Muster writes a backslash before `\`, `"`, `$` and
`` ` ``. It names the image files itself, so this matters only when the directory of the daemon's socket holds one of
those characters.

## 2. An attachment is drawn above the composer, which stays empty

The row directly above the composer says `▸ 📎 1 media attached (file, 75 B, image/png)  (ctrl+o to expand)`, or
`▸ 📎 2 media attached` for more. Ctrl+O turns it into a list with a row per image. At 60 columns the row is clipped
rather than wrapped. Ctrl+U clears the composer's text and keeps the attachments, and Backspace in an empty composer
keeps them too.

## 3. A turn can show its task count in the spinner

In a live pane on December 14, the spinner showed `1/8 steps · …` while Antigravity ran a command.
A row starting with `⎿` introduced the tasks, with checked, active and pending steps marked `✓`,
`●` and `○`. The list ended with `⋮ 2 more` just above the composer. The custom status line kept
the stock cancel hint off screen. Scrubbed and derived screens are in
`corpus/conformance/agent-detection-agy.json`.

## What this decides for Muster

Antigravity's manifest takes image pastes. It also reads an attachment as what the prompt holds. Otherwise Muster
would see an empty prompt, type a message's wake there, and send the person's image along with it.

Muster reads the spinner and its task list together, up to the composer's top border. The spinner must
start at the left edge, since Antigravity indents the model's reply. The composer stays readable for
urgent messages.
