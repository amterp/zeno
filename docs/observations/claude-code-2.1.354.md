# Claude Code 2.1.354

What Claude Code 2.1.354 leaves on screen when it is killed mid-turn, and where a session resumed
below it draws. The old spinner held an idle pane at `working`.

Seen 2026-12-21 on macOS, with Sonnet 5.6. The screens are the "claude 2.1.354" cases in
`corpus/conformance/agent-detection-recorded.json`, read from tmux panes.

## 1. A killed session's spinner stays above the session resumed below it

Claude Code's default renderer draws in the terminal's normal screen. Killed with SIGKILL mid-turn, it
leaves its last frame there, spinner included, and the shell writes from the prompt box down.
`claude --resume` then draws below that and clears nothing.

What it draws can be short. With no status line and one short request, the old spinner was the 12th
non-empty row from the bottom: the footer, the prompt box, the request, the banner, the resume command,
the shell's `killed` line and the old box's top border come after it. A status line, a command that wraps or a
longer request pushes it further up. A command that was running when Claude Code was killed is left out of
the resumed session, so it does not.

Every start drew the banner first, its first row opening with the logo `▐▛███▛█`, at 60, 110 and 170
columns. Rows above the last banner belong to an earlier session.

## 2. The fullscreen renderer leaves nothing behind

With `"tui": "fullscreen"` in its settings, the resumed session repaints the whole pane.
