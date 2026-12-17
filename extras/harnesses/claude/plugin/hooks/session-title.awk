# Exit successfully when the statusline's name matches a title the user chose.

function tail_command(path, size_bytes,    quote, pieces, count, quoted, i) {
    quote = sprintf("%c", 39)
    count = split(path, pieces, quote)
    quoted = quote pieces[1]
    for (i = 2; i <= count; i++)
        quoted = quoted quote "\\" quote quote pieces[i]
    quoted = quoted quote
    return "test -f " quoted " && tail -c " size_bytes " " quoted " 2>/dev/null"
}

{
    input = input $0 " "
}

END {
    if (!object(input)) exit 1
    session = unescape(field["session_id"])
    title = unescape(field["session_name"])
    transcript = unescape(field["transcript_path"])
    if (session == "" || title == "" || transcript !~ /^\/.*\.jsonl$/) exit 1

    # The saved title remains available after its JSONL record falls out of the transcript tail.
    session_path = substr(transcript, 1, length(transcript) - length(".jsonl"))
    basename = session_path
    sub(/^.*\//, "", basename)
    if (basename == session) {
        command = tail_command(session_path "/custom-title.json", 4096)
        found = (command | getline row) > 0 && object(row) &&
            field["by"] == "user" && unescape(field["customTitle"]) == title
        close(command)
        if (found) exit 0
    }

    # Use the latest matching record. Claude may write other titles after the one it is showing.
    command = tail_command(transcript, 65536)
    while ((command | getline row) > 0) {
        if (!index(row, "\"custom-title\"") && !index(row, "\"ai-title\"")) continue
        if (!object(row) || unescape(field["sessionId"]) != session) continue
        if (field["type"] == "custom-title" && unescape(field["customTitle"]) == title) manual = 1
        if (field["type"] == "ai-title" && unescape(field["aiTitle"]) == title) manual = 0
    }
    close(command)
    exit !manual
}
