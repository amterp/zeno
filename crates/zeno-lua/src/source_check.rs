//! What `zeno plugin check` can tell from the text of a file. Each check runs after Lua has
//! accepted the file, and finds only what is plain to see in it.

use std::ops::Range;

struct Token<'a> {
    text: &'a str,
    line: usize,
    close: Option<usize>,
}

/// The lines of `zeno.exec` calls that wait in a listener. Delimiters and block keywords
/// identify the listener's inline function and each exec call's own arguments.
pub(crate) fn missing_callbacks(source: &str) -> Vec<usize> {
    let tokens = tokens(source);
    let mut lines = Vec::new();
    for start in 0..tokens.len() {
        let Some(open) = zeno_call(&tokens, start, "on") else { continue };
        if tokens[open].text != "(" {
            continue;
        }
        let Some(listener) = fields(&tokens, open).last() else { continue };
        if tokens[listener.start].text != "function"
            || tokens[listener.start].close != Some(listener.end - 1)
        {
            continue;
        }
        let mut at = listener.start + 1;
        while at < listener.end - 1 {
            if tokens[at].text == "function" {
                at = after(&tokens, at);
                continue;
            }
            if let Some(open) = zeno_call(&tokens, at, "exec")
                && certainly_missing(&tokens, open)
            {
                lines.push(tokens[at].line);
            }
            at += 1;
        }
    }
    lines.sort_unstable();
    lines.dedup();
    lines
}

/// Where a type's file reads or sets a field of `view` that is not one of `declared`.
pub(crate) fn undeclared_fields<'a>(source: &'a str, declared: &[&str]) -> Vec<(usize, &'a str)> {
    let tokens = tokens(source);
    let mut found = Vec::new();
    for (at, used) in tokens.windows(5).enumerate() {
        let [view, dot, fields, second, name] = used else { continue };
        let is_field = view.text == "view"
            && dot.text == "."
            && fields.text == "fields"
            && second.text == "."
            && !(at > 0 && matches!(tokens[at - 1].text, "." | ":"));
        if is_field && !declared.contains(&name.text) {
            found.push((name.line, name.text));
        }
    }
    found.dedup();
    found
}

/// Where a table gives `cwd` the `path` of something, which leaves out the machine it is on.
pub(crate) fn paths_as_cwd(source: &str) -> Vec<usize> {
    let tokens = tokens(source);
    let mut lines = Vec::new();
    for (at, start) in tokens.iter().enumerate() {
        if !matches!(start.text, "{" | "," | ";")
            || tokens.get(at + 1).is_none_or(|key| key.text != "cwd")
            || tokens.get(at + 2).is_none_or(|equals| equals.text != "=")
        {
            continue;
        }
        let mut end = at + 3;
        while end < tokens.len() && !matches!(tokens[end].text, "," | ";" | "}") {
            end = after(&tokens, end);
        }
        if end >= at + 6 && tokens[end - 2].text == "." && tokens[end - 1].text == "path" {
            lines.push(tokens[end - 1].line);
        }
    }
    lines.dedup();
    lines
}

fn zeno_call(tokens: &[Token<'_>], start: usize, name: &str) -> Option<usize> {
    let call = tokens.get(start..start + 4)?;
    if start > 0 && matches!(tokens[start - 1].text, "." | ":") {
        return None;
    }
    (call[0].text == "zeno"
        && call[1].text == "."
        && call[2].text == name
        && matches!(call[3].text, "(" | "{"))
    .then_some(start + 3)
}

fn certainly_missing(tokens: &[Token<'_>], open: usize) -> bool {
    if tokens[open].text == "{" {
        return true;
    }
    let mut arguments = fields(tokens, open);
    let Some(argv) = arguments.next() else { return false };
    let Some(options) = arguments.next() else { return one_value(tokens, argv) };
    let first = &tokens[options.start];
    if first.text != "{" || first.close != Some(options.end - 1) {
        return only(tokens, options, "nil");
    }
    let mut missing = true;
    for field in fields(tokens, options.start) {
        let key = tokens[field.start].text;
        let next = field.start + 1;
        if key == "on_exit" && next < field.end && tokens[next].text == "=" {
            missing = only(tokens, next + 1..field.end, "nil");
        } else if key == "["
            && let Some(close) = tokens[field.start].close
        {
            let key = next..close;
            if only(tokens, key.clone(), "'on_exit'") || only(tokens, key.clone(), "\"on_exit\"") {
                missing = only(tokens, close + 2..field.end, "nil");
            } else if key.len() != 1 || !literal_key(tokens[key.start].text) {
                // A computed field may set on_exit.
                missing = false;
            }
        }
    }
    missing
}

fn one_value(tokens: &[Token<'_>], expression: Range<usize>) -> bool {
    let first = &tokens[expression.start];
    let last = expression.end - 1;
    if matches!(first.text, "(" | "{") && first.close == Some(last) {
        return true;
    }
    // A final function call or vararg can supply both arguments to exec.
    let last = tokens[last].text;
    !matches!(last, "..." | ")" | "}")
        && (expression.len() == 1 || !last.starts_with(['\'', '"', '[']))
}

fn only(tokens: &[Token<'_>], range: Range<usize>, text: &str) -> bool {
    range.len() == 1 && tokens[range.start].text == text
}

fn literal_key(text: &str) -> bool {
    (text.starts_with(['\'', '"']) && !text.contains('\\'))
        || text.starts_with(|c: char| c.is_ascii_digit())
}

fn fields(tokens: &[Token<'_>], open: usize) -> impl Iterator<Item = Range<usize>> {
    let end = tokens[open].close.unwrap_or(open);
    let mut start = open + 1;
    std::iter::from_fn(move || {
        if start >= end {
            return None;
        }
        let mut separator = start;
        while separator < end && !matches!(tokens[separator].text, "," | ";") {
            separator = after(tokens, separator);
        }
        let field = start..separator;
        start = separator + 1;
        Some(field)
    })
}

fn after(tokens: &[Token<'_>], at: usize) -> usize {
    tokens[at].close.unwrap_or(at) + 1
}

fn tokens(mut source: &str) -> Vec<Token<'_>> {
    let mut tokens: Vec<Token<'_>> = Vec::new();
    let mut opened: Vec<usize> = Vec::new();
    let mut line = 1;
    while !source.is_empty() {
        let (len, skip) = token(source);
        let (text, rest) = source.split_at(len);
        if !skip {
            match text {
                "(" | "[" | "{" | "function" | "if" | "do" | "repeat" => opened.push(tokens.len()),
                ")" | "]" | "}" | "end" | "until" => {
                    if let Some(open) = opened.pop() {
                        tokens[open].close = Some(tokens.len());
                    }
                }
                _ => {}
            }
            tokens.push(Token { text, line, close: None });
        }
        let mut bytes = text.bytes().peekable();
        while let Some(byte) = bytes.next() {
            if matches!(byte, b'\n' | b'\r') {
                line += 1;
                bytes.next_if(|next| matches!(next, b'\n' | b'\r') && *next != byte);
            }
        }
        source = rest;
    }
    tokens
}

fn token(source: &str) -> (usize, bool) {
    let first = source.as_bytes()[0];
    if first.is_ascii_whitespace() {
        (source.bytes().take_while(u8::is_ascii_whitespace).count(), true)
    } else if let Some(comment) = source.strip_prefix("--") {
        (
            2 + long_brackets(comment)
                .unwrap_or_else(|| comment.find(['\n', '\r']).unwrap_or(comment.len())),
            true,
        )
    } else if matches!(first, b'\'' | b'"') {
        (quoted(source, first), false)
    } else if let Some(len) = long_brackets(source) {
        (len, false)
    } else if first.is_ascii_alphanumeric() || first == b'_' {
        (
            source.bytes().take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_').count(),
            false,
        )
    } else {
        let len = ["...", "..", "=="]
            .into_iter()
            .find(|op| source.starts_with(op))
            .map_or_else(|| source.chars().next().unwrap().len_utf8(), str::len);
        (len, false)
    }
}

fn long_brackets(source: &str) -> Option<usize> {
    let rest = source.strip_prefix('[')?;
    let equals = rest.bytes().take_while(|byte| *byte == b'=').count();
    let content = rest[equals..].strip_prefix('[')?;
    let closing = format!("]{}]", &rest[..equals]);
    Some(content.find(&closing).map_or(source.len(), |at| equals + 2 + at + closing.len()))
}

fn quoted(source: &str, quote: u8) -> usize {
    let mut bytes = source.bytes().enumerate().skip(1);
    while let Some((at, byte)) = bytes.next() {
        if byte == quote {
            return at + 1;
        }
        if byte == b'\\' {
            bytes.next();
        }
    }
    source.len()
}
