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
# Needs only sh, date, tail and awk. JSON is read by the awk below, which takes the top-level
# string fields of one whole object, so a field of the same name inside a tool's result, or a
# record still being written, is not taken for the record's own.

[ -n "$MUSTER_DAEMON" ] || exit 0

# Defines `object(text)`: true when `text` is one whole JSON object, its top-level keys then in
# `key`, and each top-level string value, unescaped, in `field`. A \u escape reads as `?`, which no
# field this script compares holds.
reader='
function object(text,    n, i, c, depth, quoted, escaped, word, expect, name) {
    split("", key); split("", field)
    n = length(text); depth = 0; quoted = 0; escaped = 0
    for (i = 1; i <= n; i++) {
        c = substr(text, i, 1)
        if (quoted) {
            if (escaped) {
                escaped = 0
                if (c == "n") c = "\n"; else if (c == "t") c = "\t"; else if (c == "r") c = "\r"
                else if (c == "b") c = "\b"; else if (c == "f") c = "\f"
                else if (c == "u") { c = "?"; i += 4 }
                word = word c
            } else if (c == "\\") escaped = 1
            else if (c == "\"") {
                quoted = 0
                if (depth == 1 && expect == "key") { name = word; key[name] = 1; expect = "colon" }
                else if (depth == 1 && expect == "value") { field[name] = word; expect = "comma" }
            } else word = word c
            continue
        }
        if (c == "\"") { quoted = 1; word = "" }
        else if (c == "{" || c == "[") {
            if (depth == 0 && c != "{") return 0
            if (depth == 1) expect = "comma"
            depth++
            if (depth == 1) expect = "key"
        } else if (c == "}" || c == "]") {
            if (--depth == 0) return substr(text, i + 1) !~ /[^ \t\r\n]/
        } else if (depth == 1 && c == ":") expect = "value"
        else if (depth == 1 && c == ",") expect = "key"
        else if (depth == 0 && c !~ /[ \t\r\n]/) return 0
    }
    return 0
}'

# The transcript, from a session's own input: none for a sub-agent's, whose input names it by its
# agent_id. Its lines are joined, since a JSON string holds no raw line break.
transcript=$(awk "$reader"'
    { text = text $0 " " }
    END {
        if (object(text) && !("agent_id" in key) && field["transcript_path"] != "")
            print field["transcript_path"]
    }')
[ -n "$transcript" ] || exit 0

# A record counts from a second before the hook started, to the second: the record's time can be
# taken before the hook starts on a slow run. Formatted as the transcript's timestamps are, so the
# two compare as text.
before=$(($(date -u +%s) - 1))
since=$(date -u -r "$before" +%Y-%m-%dT%H:%M:%S 2>/dev/null ||
    date -u -d "@$before" +%Y-%m-%dT%H:%M:%S 2>/dev/null) || exit 0

# The id of the first boundary in the transcript's last megabyte from `since` on. A record is under
# a kilobyte, and what follows it by the time this looks is the compaction's summary.
boundary() {
    tail -c 1048576 "$transcript" 2>/dev/null | awk -v since="$since" "$reader"'
        index($0, "compact_boundary") && object($0) && field["subtype"] == "compact_boundary" &&
            field["timestamp"] >= since && field["uuid"] != "" {
            print field["uuid"]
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
