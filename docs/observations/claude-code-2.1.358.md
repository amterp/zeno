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
