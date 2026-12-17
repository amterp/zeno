#!/bin/sh
# A Claude Code statusline command that tells Zeno how full this session's context is,
# which model it is running and at what effort, what it has cost and what the session is called,
# then draws your statusline.
#
#   "statusLine": { "type": "command", "refreshInterval": 2,
#                   "command": "/path/to/statusline.sh ~/.claude/your-statusline.sh" }
#
# Claude Code runs it on every message, and every refreshInterval seconds: a /rename does not run
# it, so without the interval the pane takes a session's new name at its next message.
#
# A command after it gets Claude Code's JSON on stdin, as it would have, and draws the line.
# With none, this draws the model and how full the context is.
#
# Outside a Zeno pane it only draws: $ZENO_DAEMON is how a pane reaches the daemon that owns
# it. The report uses standard shell tools. Drawing the line with no command after this one needs
# jq. The report runs in the background, so a slow daemon never holds the line up.

# The x keeps the trailing newline, which $( ) would strip: the command after this reads what
# Claude Code wrote, byte for byte.
input=$(cat; printf x)
input=${input%x}

if [ -n "$ZENO_DAEMON" ]; then
    # Claude Code reads the line until every writer has closed it, so the background job's own
    # output goes nowhere. Redirecting only the call inside it would leave the job holding the
    # line open until the report finished. An empty --session-name first says the session has
    # no name when the JSON has none, and an empty --effort that its model takes no effort. The
    # session id says whose context it is: after /clear the JSON has a new session's id and no
    # context, and the pane forgets the last session's. Claude can also leave usage null or
    # all zero on resume until the next turn. --from-sum skips both, leaving the count unknown.
    # The report sends token counts without Claude Code's percent because
    # Claude Code's used_percentage is of the smaller window it compacts at, and the report
    # works out the percent of the whole window from the counts.
    {
        set --
        hooks=${0%/*}/hooks
        if printf '%s' "$input" | LC_ALL=C awk -f "$hooks/json-reader.awk" -f "$hooks/session-title.awk"; then
            set -- --fact session_name_user_chosen=true
        fi
        printf '%s' "$input" | "$ZENO_DAEMON" report --agent claude --session-name '' --effort '' \
            --context-tokens '' \
            --from context-window-tokens=/context_window/context_window_size \
            --from-sum context-tokens=/context_window/current_usage/input_tokens,/context_window/current_usage/cache_creation_input_tokens,/context_window/current_usage/cache_read_input_tokens \
            --from context-session=/session_id \
            --from model=/model/display_name \
            --from effort=/effort/level \
            --from cost-usd=/cost/total_cost_usd \
            --from session-name=/session_name "$@"
    } >/dev/null 2>&1 &
fi

if [ $# -gt 0 ]; then
    printf '%s' "$input" | "$@"
else
    printf '%s' "$input" | jq -r \
        '"\(.model.display_name // "")  \(.context_window.used_percentage // 0 | floor)% context"' \
        2>/dev/null
fi
