#!/bin/sh
# Claude Code's PostCompact hook: tells the Zeno daemon that owns this pane that the session's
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
# Needs only sh, date, tail and awk. JSON is read by the awk below, which takes the top-level
# string fields of one whole object, so a field of the same name inside a tool's result, or a
# record still being written, is not taken for the record's own.

[ -n "$ZENO_DAEMON" ] || exit 0

reader=$(cat "${0%/*}/json-reader.awk") || exit 0

# The transcript, from a session's own input: none for a sub-agent's, whose input names it by its
# agent_id. Its lines are joined, since a JSON string holds no raw line break.
transcript=$(LC_ALL=C awk "$reader"'
    { text = text $0 " " }
    END {
        if (object(text) && !("agent_id" in key) && field["transcript_path"] != "")
            print unescape(field["transcript_path"])
    }')
[ -n "$transcript" ] || exit 0

# A record counts from a second before the hook started, to the second: the record's time can be
# taken before the hook starts on a slow run. Formatted as the transcript's timestamps are, so the
# two compare as text.
before=$(($(date -u +%s) - 1))
since=$(date -u -r "$before" +%Y-%m-%dT%H:%M:%S 2>/dev/null ||
    date -u -d "@$before" +%Y-%m-%dT%H:%M:%S 2>/dev/null) || exit 0

# Read the first recent boundary in the transcript's last megabyte. Its trigger belongs to
# that boundary even if another compaction's asynchronous hook finds it.
boundary() {
    tail -c 1048576 "$transcript" 2>/dev/null | LC_ALL=C awk -v since="$since" "$reader"'
        index($0, "compact_boundary") && object($0, "compactMetadata") &&
            unescape(field["subtype"]) == "compact_boundary" &&
            unescape(field["timestamp"]) >= since && unescape(field["uuid"]) != "" {
            id = unescape(field["uuid"])
            manual = object(member_json) && unescape(field["trigger"]) == "manual"
            print (manual ? "manual" : "context"), id
            exit
        }'
}

# Five seconds, measured in tens of milliseconds on a harness with a large transcript to write.
tries=50
while [ "$tries" -gt 0 ]; do
    record=$(boundary)
    if [ -n "$record" ]; then
        set --
        case "$record" in
            "manual "*) set -- --fact compacting=false ;;
        esac
        exec "$ZENO_DAEMON" report --agent claude --context-compacted \
            --context-change-id "${record#* }" "$@"
    fi
    tries=$((tries - 1))
    sleep 0.1
done
