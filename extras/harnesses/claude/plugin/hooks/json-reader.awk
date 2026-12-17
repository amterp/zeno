# object(text, member) checks for one whole JSON object and leaves its top-level keys in key
# and escaped string values in field. If member names a top-level object, its JSON goes in
# member_json. unescape(value) gives an empty string for a malformed or NUL escape, since no
# path or id holds one. Splitting at quotes lets the reader scan a long string in a tool result
# once. Run in the C locale so text is bytes.
function object(text, member,    n, s, k, j, c, len, depth, quoted, expect, name, start, at, member_at) {
    split("", key); split("", field); member_json = ""
    n = split(text, s, "\"")
    depth = 0; quoted = 0; at = 1
    for (k = 1; k <= n; k++) {
        len = length(s[k])
        if (quoted) {
            # After an odd run of backslashes the quote is escaped, and the string goes on.
            if (k < n && backslashes_ending(s[k], len) % 2) { at += len + 1; continue }
            quoted = 0
            if (depth == 1 && expect == "key") {
                name = substr(text, start, at + len - start); key[name] = 1; expect = "colon"
            } else if (depth == 1 && expect == "value") {
                field[name] = substr(text, start, at + len - start); expect = "comma"
            }
            at += len + 1
            continue
        }
        for (j = 1; j <= len; j++) {
            c = substr(s[k], j, 1)
            if (c == "{" || c == "[") {
                if (depth == 0 && c != "{") return 0
                if (depth == 1 && expect == "value" && name == member && c == "{")
                    member_at = at + j - 1
                if (depth == 1) expect = "comma"
                depth++
                if (depth == 1) expect = "key"
            } else if (c == "}" || c == "]") {
                if (--depth == 0) return k == n && substr(s[k], j + 1) !~ /[^ \t\r\n]/
                if (depth == 1 && member_at) {
                    member_json = substr(text, member_at, at + j - member_at)
                    member_at = 0
                }
            } else if (depth == 1 && c == ":") expect = "value"
            else if (depth == 1 && c == ",") expect = "key"
            else if (depth == 0 && c !~ /[ \t\r\n]/) return 0
        }
        if (k < n && depth == 0) return 0
        at += len + 1; quoted = 1; start = at
    }
    return 0
}
# Counted from the end: a regular expression for the run is retried from every backslash in it.
function backslashes_ending(text, len,    i) {
    for (i = len; i > 0 && substr(text, i, 1) == "\\"; i--) ;
    return len - i
}
function unescape(value,    out, p, c, code, low) {
    out = ""
    while ((p = index(value, "\\")) > 0) {
        out = out substr(value, 1, p - 1); c = substr(value, p + 1, 1)
        value = substr(value, p + 2)
        if (c == "n") out = out "\n"; else if (c == "t") out = out "\t"
        else if (c == "r") out = out "\r"; else if (c == "b") out = out "\b"
        else if (c == "f") out = out "\f"
        else if (c == "u") {
            code = hex(substr(value, 1, 4)); value = substr(value, 5)
            if (code <= 0) return ""
            if (code >= 55296 && code < 56320 && substr(value, 1, 2) == "\\u") {
                low = hex(substr(value, 3, 4))
                if (low >= 56320 && low < 57344) {
                    code = 65536 + (code - 55296) * 1024 + low - 56320; value = substr(value, 7)
                }
            }
            out = out utf8(code)
        } else out = out c
    }
    return out value
}
function hex(digits,    i, d, v) {
    v = 0
    for (i = 1; i <= 4; i++) {
        d = index("0123456789abcdef", tolower(substr(digits, i, 1)))
        if (d == 0) return -1
        v = v * 16 + d - 1
    }
    return v
}
function utf8(c) {
    if (c < 128) return sprintf("%c", c)
    if (c < 2048) return sprintf("%c%c", 192 + int(c / 64), 128 + c % 64)
    if (c < 65536) return sprintf("%c%c%c", 224 + int(c / 4096), 128 + int(c / 64) % 64, 128 + c % 64)
    return sprintf("%c%c%c%c", 240 + int(c / 262144), 128 + int(c / 4096) % 64, 128 + int(c / 64) % 64, 128 + c % 64)
}
