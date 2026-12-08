# Antigravity CLI 1.5.26

What differs from [1.5.14](antigravity-1.5.14.md) in a turn at work, seen at 80×24 on macOS under a status line of the
person's own. `muster pane capture` recorded ten screens of one turn. Three are in
`corpus/conformance/agent-detection-agy.json`, with the account's email and the workspace cut out.

- **A custom status line replaces the line below the composer**, where Antigravity otherwise draws `esc to cancel`.
  That text is then nowhere on the screen during a turn.
- **The spinner is in the first column of the row above the composer**, followed by spaces and text. Only a
  `└ Tip: ...` row was seen between them. The model's own text is indented two spaces, so a braille character in it
  does not start a row.
- **The text after the spinner is either what it is doing or a summary of its thinking**: `Reading file...`, or
  `Iterating over ... blocks until a newline or end-of... 11s`. A summary can begin with any word.

Muster therefore reads a spinner there as a turn at work, with or without `esc to cancel`.
