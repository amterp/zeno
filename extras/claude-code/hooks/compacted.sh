#!/bin/sh
# Claude Code's PostCompact hook: tells the Muster daemon that owns this pane that the session's
# context was compacted, naming the compaction by its boundary record's id.
#
# A sub-agent's compaction fires PostCompact with its parent's session id and transcript path,
# and with no agent_id, so the hook's input cannot tell the two apart. The transcripts can: each
# agent's compaction leaves its compact_boundary record in that agent's own file
# (docs/observations/claude-code-2.1.319.md). The record lands a moment after the hook starts, so
# this waits for it, which is why the hook runs asynchronously. A sub-agent's hook waiting here can
# find a boundary its parent writes meanwhile, so the report names the boundary, and the daemon
# takes one compaction once however many hooks found it.
#
# Needs only sh, date, tail, awk and sed: transcripts are compact JSON, one record a line.

[ -n "$MUSTER_DAEMON" ] || exit 0
input=$(cat)
case "$input" in *'"agent_id":'*|*'"agent_id" :'*) exit 0 ;; esac
transcript=$(printf '%s' "$input" | sed -n 's/.*"transcript_path" *: *"\([^"]*\)".*/\1/p')
[ -n "$transcript" ] || exit 0

# A record counts from a second before the hook started, to the second: the record's time can be
# taken before the hook starts on a slow run. Formatted as the transcript's timestamps are, so the
# two compare as text.
before=$(($(date -u +%s) - 1))
since=$(date -u -r "$before" +%Y-%m-%dT%H:%M:%S 2>/dev/null ||
    date -u -d "@$before" +%Y-%m-%dT%H:%M:%S 2>/dev/null) || exit 0

# The id of the first boundary in the transcript's last megabyte from `since` on. A record is under
# a kilobyte, and what follows it by the time this looks is the compaction's summary. A line cut
# off by the tail or still being written has no timestamp or id, and is no record.
boundary() {
    tail -c 1048576 "$transcript" 2>/dev/null | awk -v since="$since" '
        index($0, "\"subtype\":\"compact_boundary\"") {
            if (!match($0, /"timestamp":"[^"]*"/)) next
            at = substr($0, RSTART + 13, RLENGTH - 14)
            if (at < since) next
            if (!match($0, /"uuid":"[^"]*"/)) next
            print substr($0, RSTART + 8, RLENGTH - 9)
            exit
        }'
}

# Five seconds, measured in tens of milliseconds on a harness with a large transcript to write.
tries=50
while [ "$tries" -gt 0 ]; do
    id=$(boundary)
    if [ -n "$id" ]; then
        exec "$MUSTER_DAEMON" report --agent claude --context-compacted --context-change-id "$id"
    fi
    tries=$((tries - 1))
    sleep 0.1
done
