//! `string.find`, `string.match`, `string.gmatch` and `string.gsub` for a plugin's state: Lua
//! 5.4's pattern matcher (`lstrlib.c`), ported so that it counts its work and charges it to the
//! handler's budget (`docs/lua-plugins.md`, section 7.2).
//!
//! Lua's own matcher is C, which runs no Lua instructions, so the instruction hook never fires
//! inside it: a pattern that backtracks over a long subject ran until the daemon was killed. This
//! one charges a step for every position it tries, and stops with the budget's own error once the
//! handler's instructions or wall time are spent. It matches what Lua's does, byte for byte, which
//! a differential test against the stock library holds it to.

use std::sync::Arc;

use mlua::{Function, Lua, MultiValue, Table, Value};

/// Lua's `LUA_MAXCAPTURES`.
const MAX_CAPTURES: usize = 32;
/// Lua's `MAXCCALLS`: how deep the matcher recurses before it calls a pattern too complex.
const MAX_DEPTH: usize = 200;
/// How many steps the matcher takes between two charges to the budget.
const STEPS_PER_CHARGE: u64 = 4096;
const ESCAPE: u8 = b'%';
const SPECIALS: &[u8] = b"^$*+?.([%-";

/// Adds `steps` to the running handler's budget, and says why it stops when it is spent.
pub(crate) type Charge = Arc<dyn Fn(u64) -> Result<(), String> + Send + Sync>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Length {
    Unfinished,
    Position,
    Bytes(usize),
}

#[derive(Clone, Copy)]
struct Capture {
    start: usize,
    length: Length,
}

/// A match's answer, or why it stopped short of one: a malformed pattern, or a spent budget.
type Found<T> = Result<T, String>;

struct Matcher<'a> {
    subject: &'a [u8],
    pattern: &'a [u8],
    depth: usize,
    level: usize,
    captures: [Capture; MAX_CAPTURES],
    steps: u64,
    charge: &'a Charge,
}

impl<'a> Matcher<'a> {
    fn new(subject: &'a [u8], pattern: &'a [u8], charge: &'a Charge) -> Matcher<'a> {
        Matcher {
            subject,
            pattern,
            depth: MAX_DEPTH,
            level: 0,
            captures: [Capture { start: 0, length: Length::Unfinished }; MAX_CAPTURES],
            steps: 0,
            charge,
        }
    }

    /// Lua's `reprepstate`, before each attempt at a new position.
    fn reset(&mut self) {
        self.level = 0;
        self.depth = MAX_DEPTH;
    }

    fn step(&mut self) -> Found<()> {
        self.step_by(1)
    }

    /// Counts `steps` of work, a byte examined each, and charges them once enough are counted.
    fn step_by(&mut self, steps: usize) -> Found<()> {
        self.steps += steps as u64;
        if self.steps >= STEPS_PER_CHARGE {
            (self.charge)(std::mem::take(&mut self.steps))?;
        }
        Ok(())
    }

    /// Charges what was counted since the last charge, once a call is done.
    fn settle(&mut self) -> Result<(), String> {
        (self.charge)(std::mem::take(&mut self.steps))
    }

    /// The pattern's byte at `at`, or 0 past its end, as C reads the terminating NUL.
    fn p(&self, at: usize) -> u8 {
        self.pattern.get(at).copied().unwrap_or(0)
    }

    fn s(&self, at: usize) -> u8 {
        self.subject.get(at).copied().unwrap_or(0)
    }

    fn class_end(&mut self, start: usize) -> Found<usize> {
        let end = self.scan_class(start);
        // Charged for what it scanned, a malformed class too, before saying so.
        self.step_by(end.as_ref().map_or(self.pattern.len(), |end| *end).saturating_sub(start))?;
        end
    }

    fn scan_class(&self, mut p: usize) -> Found<usize> {
        let end = self.pattern.len();
        let c = self.p(p);
        p += 1;
        if c == ESCAPE {
            if p >= end {
                return Err(error("malformed pattern (ends with '%')"));
            }
            return Ok(p + 1);
        }
        if c == b'[' {
            if self.p(p) == b'^' {
                p += 1;
            }
            loop {
                if p >= end {
                    return Err(error("malformed pattern (missing ']')"));
                }
                let c = self.p(p);
                p += 1;
                if c == ESCAPE && p < end {
                    p += 1;
                }
                if self.p(p) == b']' {
                    break;
                }
            }
            return Ok(p + 1);
        }
        Ok(p)
    }

    fn bracket_class(&self, c: u8, mut p: usize, class_end: usize) -> bool {
        let mut matched = true;
        if self.p(p + 1) == b'^' {
            matched = false;
            p += 1;
        }
        loop {
            p += 1;
            if p >= class_end {
                break;
            }
            if self.p(p) == ESCAPE {
                p += 1;
                if class(c, self.p(p)) {
                    return matched;
                }
            } else if self.p(p + 1) == b'-' && p + 2 < class_end {
                p += 2;
                if self.p(p - 2) <= c && c <= self.p(p) {
                    return matched;
                }
            } else if self.p(p) == c {
                return matched;
            }
        }
        !matched
    }

    /// Whether the class from `p` to `ep` matches the subject's byte at `s`, charged for the
    /// class's length, which a set scans.
    fn single(&mut self, s: usize, p: usize, ep: usize) -> Found<bool> {
        self.step_by(ep - p)?;
        if s >= self.subject.len() {
            return Ok(false);
        }
        let c = self.subject[s];
        Ok(match self.p(p) {
            b'.' => true,
            ESCAPE => class(c, self.p(p + 1)),
            b'[' => self.bracket_class(c, p, ep - 1),
            other => other == c,
        })
    }

    fn matches(&mut self, s: usize, p: usize) -> Found<Option<usize>> {
        if self.depth == 0 {
            return Err(error("pattern too complex"));
        }
        self.depth -= 1;
        let found = self.matching(s, p);
        self.depth += 1;
        found
    }

    fn matching(&mut self, mut s: usize, mut p: usize) -> Found<Option<usize>> {
        let end = self.pattern.len();
        loop {
            self.step()?;
            if p == end {
                return Ok(Some(s));
            }
            match self.p(p) {
                b'(' => {
                    return if self.p(p + 1) == b')' {
                        self.start_capture(s, p + 2, Length::Position)
                    } else {
                        self.start_capture(s, p + 1, Length::Unfinished)
                    };
                }
                b')' => return self.end_capture(s, p + 1),
                b'$' if p + 1 == end => {
                    return Ok((s == self.subject.len()).then_some(s));
                }
                ESCAPE if self.p(p + 1) == b'b' => {
                    let Some(after) = self.balance(s, p + 2)? else { return Ok(None) };
                    s = after;
                    p += 4;
                }
                ESCAPE if self.p(p + 1) == b'f' => {
                    p += 2;
                    if self.p(p) != b'[' {
                        return Err(error("missing '[' after '%f' in pattern"));
                    }
                    let ep = self.class_end(p)?;
                    self.step_by(2 * (ep - p))?;
                    let previous = if s == 0 { 0 } else { self.s(s - 1) };
                    let current = self.s(s);
                    if !self.bracket_class(previous, p, ep - 1)
                        && self.bracket_class(current, p, ep - 1)
                    {
                        p = ep;
                        continue;
                    }
                    return Ok(None);
                }
                ESCAPE if self.p(p + 1).is_ascii_digit() => {
                    let Some(after) = self.match_capture(s, self.p(p + 1))? else {
                        return Ok(None);
                    };
                    s = after;
                    p += 2;
                }
                _ => {
                    let ep = self.class_end(p)?;
                    let next = self.p(ep);
                    if !self.single(s, p, ep)? {
                        if matches!(next, b'*' | b'?' | b'-') {
                            p = ep + 1;
                            continue;
                        }
                        return Ok(None);
                    }
                    match next {
                        b'?' => {
                            if let Some(found) = self.matches(s + 1, ep + 1)? {
                                return Ok(Some(found));
                            }
                            p = ep + 1;
                        }
                        b'+' => return self.max_expand(s + 1, p, ep),
                        b'*' => return self.max_expand(s, p, ep),
                        b'-' => return self.min_expand(s, p, ep),
                        _ => {
                            s += 1;
                            p = ep;
                        }
                    }
                }
            }
        }
    }

    fn max_expand(&mut self, s: usize, p: usize, ep: usize) -> Found<Option<usize>> {
        let mut count = 0;
        while self.single(s + count, p, ep)? {
            count += 1;
        }
        loop {
            if let Some(found) = self.matches(s + count, ep + 1)? {
                return Ok(Some(found));
            }
            if count == 0 {
                return Ok(None);
            }
            count -= 1;
        }
    }

    fn min_expand(&mut self, mut s: usize, p: usize, ep: usize) -> Found<Option<usize>> {
        loop {
            if let Some(found) = self.matches(s, ep + 1)? {
                return Ok(Some(found));
            }
            if !self.single(s, p, ep)? {
                return Ok(None);
            }
            s += 1;
        }
    }

    fn start_capture(&mut self, s: usize, p: usize, length: Length) -> Found<Option<usize>> {
        if self.level >= MAX_CAPTURES {
            return Err(error("too many captures"));
        }
        self.captures[self.level] = Capture { start: s, length };
        self.level += 1;
        let found = self.matches(s, p)?;
        if found.is_none() {
            self.level -= 1;
        }
        Ok(found)
    }

    fn end_capture(&mut self, s: usize, p: usize) -> Found<Option<usize>> {
        let open = (0..self.level)
            .rev()
            .find(|&at| self.captures[at].length == Length::Unfinished)
            .ok_or_else(|| error("invalid pattern capture"))?;
        self.captures[open].length = Length::Bytes(s - self.captures[open].start);
        let found = self.matches(s, p)?;
        if found.is_none() {
            self.captures[open].length = Length::Unfinished;
        }
        Ok(found)
    }

    fn balance(&mut self, s: usize, p: usize) -> Found<Option<usize>> {
        if p + 1 >= self.pattern.len() {
            return Err(error("malformed pattern (missing arguments to '%b')"));
        }
        if s >= self.subject.len() || self.subject[s] != self.p(p) {
            return Ok(None);
        }
        let (open, close) = (self.p(p), self.p(p + 1));
        let mut depth = 1;
        let mut at = s + 1;
        while at < self.subject.len() {
            self.step()?;
            let c = self.subject[at];
            if c == close {
                depth -= 1;
                if depth == 0 {
                    return Ok(Some(at + 1));
                }
            } else if c == open {
                depth += 1;
            }
            at += 1;
        }
        Ok(None)
    }

    fn match_capture(&mut self, s: usize, digit: u8) -> Found<Option<usize>> {
        let at = self.check_capture(digit)?;
        // Lua reads a position capture's length as a size no subject has left, so it matches
        // nothing.
        let Length::Bytes(length) = self.captures[at].length else { return Ok(None) };
        self.step_by(length)?;
        let start = self.captures[at].start;
        let captured = &self.subject[start..start + length];
        Ok(self.subject.get(s..s + length).filter(|here| *here == captured).map(|_| s + length))
    }

    fn check_capture(&self, digit: u8) -> Found<usize> {
        let at = usize::from(digit).wrapping_sub(usize::from(b'1'));
        if at >= self.level || self.captures[at].length == Length::Unfinished {
            return Err(error(&format!("invalid capture index %{}", at.wrapping_add(1))));
        }
        Ok(at)
    }

    /// Capture `at` of a match from `s` to `e`, or the whole match when the pattern has none.
    fn capture(&self, lua: &Lua, at: usize, s: usize, e: usize) -> mlua::Result<Value> {
        if at >= self.level {
            if at != 0 {
                return Err(mlua::Error::runtime(format!("invalid capture index %{}", at + 1)));
            }
            return lua.create_string(&self.subject[s..e]).map(Value::String);
        }
        let Capture { start, length } = self.captures[at];
        match length {
            Length::Unfinished => Err(mlua::Error::runtime("unfinished capture")),
            Length::Position => Ok(Value::Integer(position(start + 1))),
            Length::Bytes(length) => {
                lua.create_string(&self.subject[start..start + length]).map(Value::String)
            }
        }
    }

    /// Every capture of a match from `s` to `e`, or the whole match when the pattern has none
    /// and `whole` is set.
    fn captures(&self, lua: &Lua, s: usize, e: usize, whole: bool) -> mlua::Result<MultiValue> {
        let count = if self.level == 0 && whole { 1 } else { self.level };
        (0..count).map(|at| self.capture(lua, at, s, e)).collect()
    }
}

fn error(message: &str) -> String {
    message.to_string()
}

fn stopped(message: String) -> mlua::Error {
    mlua::Error::runtime(message)
}

fn position(at: usize) -> i64 {
    i64::try_from(at).unwrap_or(i64::MAX)
}

/// Lua's `match_class`, in the C locale.
fn class(c: u8, class: u8) -> bool {
    let found = match class.to_ascii_lowercase() {
        b'a' => c.is_ascii_alphabetic(),
        b'c' => c.is_ascii_control(),
        b'd' => c.is_ascii_digit(),
        b'g' => c.is_ascii_graphic(),
        b'l' => c.is_ascii_lowercase(),
        b'p' => c.is_ascii_punctuation(),
        b's' => matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c),
        b'u' => c.is_ascii_uppercase(),
        b'w' => c.is_ascii_alphanumeric(),
        b'x' => c.is_ascii_hexdigit(),
        // Deprecated, and still in Lua 5.4.
        b'z' => c == 0,
        _ => return class == c,
    };
    if class.is_ascii_uppercase() { !found } else { found }
}

/// Lua's `posrelatI`: a 1-based start from a possibly negative `init`, at least 1.
fn start_at(init: i64, length: usize) -> usize {
    let length = position(length);
    let at = if init > 0 {
        init
    } else if init == 0 || init < -length {
        1
    } else {
        length + init + 1
    };
    usize::try_from(at).unwrap_or(usize::MAX)
}

/// A string argument, as `luaL_checklstring` takes one: a number is turned into its text.
fn text(lua: &Lua, value: Option<&Value>, at: usize, name: &str) -> mlua::Result<mlua::LuaString> {
    let given = value.cloned().unwrap_or(Value::Nil);
    let type_name = given.type_name();
    lua.coerce_string(given)?.ok_or_else(|| {
        mlua::Error::runtime(format!(
            "bad argument #{at} to '{name}' (string expected, got {})",
            if type_name == "nil" { "no value" } else { type_name }
        ))
    })
}

fn integer(lua: &Lua, value: Option<&Value>, at: usize, name: &str) -> mlua::Result<Option<i64>> {
    match value {
        None | Some(Value::Nil) => Ok(None),
        Some(value) => lua.coerce_integer(value.clone())?.map(Some).ok_or_else(|| {
            mlua::Error::runtime(format!(
                "bad argument #{at} to '{name}' (number has no integer representation)"
            ))
        }),
    }
}

/// Lua's `lmemfind`: where `needle` first occurs in `haystack`. Each start costs a step, and
/// one whose first byte matches costs the needle's length more, for the comparison.
fn find_plain(haystack: &[u8], needle: &[u8], charge: &Charge) -> Result<Option<usize>, String> {
    if needle.is_empty() {
        return Ok(Some(0));
    }
    if needle.len() > haystack.len() {
        return Ok(None);
    }
    let mut pending = 0u64;
    for at in 0..=haystack.len() - needle.len() {
        pending += 1;
        if haystack[at] == needle[0] {
            pending += needle.len() as u64;
            if haystack[at..].starts_with(needle) {
                charge(pending)?;
                return Ok(Some(at));
            }
        }
        if pending >= STEPS_PER_CHARGE {
            charge(pending)?;
            pending = 0;
        }
    }
    charge(pending)?;
    Ok(None)
}

/// `string.find` when `find`, `string.match` otherwise.
fn find_or_match(
    lua: &Lua,
    args: &MultiValue,
    find: bool,
    charge: &Charge,
) -> mlua::Result<MultiValue> {
    let name = if find { "find" } else { "match" };
    let subject = text(lua, args.front(), 1, name)?;
    let pattern = text(lua, args.get(1), 2, name)?;
    let (subject, pattern) = (subject.as_bytes(), pattern.as_bytes());
    let init = start_at(integer(lua, args.get(2), 3, name)?.unwrap_or(1), subject.len());
    if init > subject.len() + 1 {
        return Ok(MultiValue::from_iter([Value::Nil]));
    }
    let plain =
        args.get(3).is_some_and(|plain| !matches!(plain, Value::Nil | Value::Boolean(false)));
    if find && (plain || !pattern.iter().any(|c| SPECIALS.contains(c))) {
        let found =
            find_plain(&subject[init - 1..], &pattern, charge).map_err(mlua::Error::runtime)?;
        return Ok(match found {
            Some(at) => {
                let start = init - 1 + at;
                MultiValue::from_iter([
                    Value::Integer(position(start + 1)),
                    Value::Integer(position(start + pattern.len())),
                ])
            }
            None => MultiValue::from_iter([Value::Nil]),
        });
    }
    let anchored = pattern.first() == Some(&b'^');
    let body = if anchored { &pattern[1..] } else { &pattern[..] };
    let mut matcher = Matcher::new(&subject, body, charge);
    let mut s = init - 1;
    loop {
        matcher.reset();
        if let Some(e) = matcher.matches(s, 0).map_err(stopped)? {
            matcher.settle().map_err(mlua::Error::runtime)?;
            if find {
                let mut found = MultiValue::from_iter([
                    Value::Integer(position(s + 1)),
                    Value::Integer(position(e)),
                ]);
                found.extend(matcher.captures(lua, s, e, false)?);
                return Ok(found);
            }
            return matcher.captures(lua, s, e, true);
        }
        s += 1;
        if s > subject.len() || anchored {
            break;
        }
    }
    matcher.settle().map_err(mlua::Error::runtime)?;
    Ok(MultiValue::from_iter([Value::Nil]))
}

fn gmatch(lua: &Lua, args: &MultiValue, charge: &Charge) -> mlua::Result<Function> {
    let subject = text(lua, args.front(), 1, "gmatch")?;
    let pattern = text(lua, args.get(1), 2, "gmatch")?;
    let length = subject.as_bytes().len();
    let mut at = start_at(integer(lua, args.get(2), 3, "gmatch")?.unwrap_or(1), length) - 1;
    if at > length {
        at = length + 1;
    }
    let charge = Arc::clone(charge);
    let mut last: Option<usize> = None;
    lua.create_function_mut(move |lua, ()| {
        let (subject, pattern) = (subject.as_bytes(), pattern.as_bytes());
        let mut matcher = Matcher::new(&subject, &pattern, &charge);
        while at <= subject.len() {
            matcher.reset();
            if let Some(e) = matcher.matches(at, 0).map_err(stopped)?
                && Some(e) != last
            {
                matcher.settle().map_err(mlua::Error::runtime)?;
                let start = at;
                at = e;
                last = Some(e);
                return matcher.captures(lua, start, e, true);
            }
            at += 1;
        }
        matcher.settle().map_err(mlua::Error::runtime)?;
        Ok(MultiValue::new())
    })
}

/// Appends `bytes` to `gsub`'s result, refused once the result would pass `room`, what the
/// state's memory cap had left when the call began.
fn grow(out: &mut Vec<u8>, bytes: &[u8], room: usize) -> mlua::Result<()> {
    if out.len() + bytes.len() > room {
        return Err(mlua::Error::runtime("not enough memory"));
    }
    out.extend_from_slice(bytes);
    Ok(())
}

/// What `gsub` puts in place of one match.
enum Replacement {
    Text(Vec<u8>),
    Table(Table),
    Function(Function),
}

/// `string.gsub`. Its result is built outside Lua's allocator, so it is held to what is left of
/// the state's `memory_bytes`, as Lua's own buffer would be.
fn gsub(
    lua: &Lua,
    args: &MultiValue,
    charge: &Charge,
    memory_bytes: usize,
) -> mlua::Result<MultiValue> {
    let subject = text(lua, args.front(), 1, "gsub")?;
    let pattern = text(lua, args.get(1), 2, "gsub")?;
    let replacement = match args.get(2) {
        Some(value @ (Value::String(_) | Value::Integer(_) | Value::Number(_))) => {
            Replacement::Text(text(lua, Some(value), 3, "gsub")?.as_bytes().to_vec())
        }
        Some(Value::Table(table)) => Replacement::Table(table.clone()),
        Some(Value::Function(function)) => Replacement::Function(function.clone()),
        other => {
            return Err(mlua::Error::runtime(format!(
                "bad argument #3 to 'gsub' (string/function/table expected, got {})",
                other.map_or("no value", Value::type_name)
            )));
        }
    };
    let (subject, pattern) = (subject.as_bytes(), pattern.as_bytes());
    let most = integer(lua, args.get(3), 4, "gsub")?.unwrap_or(position(subject.len()) + 1);
    let anchored = pattern.first() == Some(&b'^');
    let body = if anchored { &pattern[1..] } else { &pattern[..] };
    let mut matcher = Matcher::new(&subject, body, charge);
    let room = memory_bytes.saturating_sub(lua.used_memory());
    let mut out = Vec::new();
    let (mut s, mut count, mut last) = (0usize, 0i64, None);
    while count < most {
        matcher.reset();
        let found = matcher.matches(s, 0).map_err(stopped)?;
        match found {
            Some(e) if Some(e) != last => {
                count += 1;
                // A function or table replacement runs Lua, which the hook charges itself.
                matcher.settle().map_err(mlua::Error::runtime)?;
                replace(lua, &matcher, &replacement, s, e, &mut out, room)?;
                s = e;
                last = Some(e);
            }
            _ if s < subject.len() => {
                grow(&mut out, &subject[s..=s], room)?;
                s += 1;
            }
            _ => break,
        }
        if anchored {
            break;
        }
    }
    matcher.settle().map_err(mlua::Error::runtime)?;
    if s < subject.len() {
        grow(&mut out, &subject[s..], room)?;
    }
    Ok(MultiValue::from_iter([Value::String(lua.create_string(&out)?), Value::Integer(count)]))
}

fn replace(
    lua: &Lua,
    matcher: &Matcher<'_>,
    replacement: &Replacement,
    s: usize,
    e: usize,
    out: &mut Vec<u8>,
    room: usize,
) -> mlua::Result<()> {
    let value = match replacement {
        Replacement::Text(text) => {
            let mut at = 0;
            while at < text.len() {
                let c = text[at];
                at += 1;
                if c != ESCAPE {
                    grow(out, &[c], room)?;
                    continue;
                }
                let Some(&next) = text.get(at) else {
                    return Err(mlua::Error::runtime("invalid use of '%' in replacement string"));
                };
                at += 1;
                if next == ESCAPE {
                    grow(out, &[ESCAPE], room)?;
                } else if next.is_ascii_digit() {
                    let captured = if next == b'0' {
                        Value::String(lua.create_string(&matcher.subject[s..e])?)
                    } else {
                        let index = usize::from(next - b'1');
                        matcher.capture(lua, index, s, e)?
                    };
                    match lua.coerce_string(captured)? {
                        Some(captured) => grow(out, &captured.as_bytes(), room)?,
                        None => unreachable!("a capture is a string or an integer"),
                    }
                } else {
                    return Err(mlua::Error::runtime("invalid use of '%' in replacement string"));
                }
            }
            return Ok(());
        }
        Replacement::Table(table) => table.get::<Value>(matcher.capture(lua, 0, s, e)?)?,
        Replacement::Function(function) => {
            function.call::<Value>(matcher.captures(lua, s, e, true)?)?
        }
    };
    match value {
        Value::Nil | Value::Boolean(false) => grow(out, &matcher.subject[s..e], room)?,
        value @ (Value::String(_) | Value::Integer(_) | Value::Number(_)) => {
            if let Some(text) = lua.coerce_string(value)? {
                grow(out, &text.as_bytes(), room)?;
            }
        }
        other => {
            return Err(mlua::Error::runtime(format!(
                "invalid replacement value (a {})",
                other.type_name()
            )));
        }
    }
    Ok(())
}

/// Puts the four functions in the state's `string` table, which is also the `__index` of every
/// string, so `s:find(p)` reaches them too.
pub(crate) fn install(lua: &Lua, charge: &Charge, memory_bytes: usize) -> mlua::Result<()> {
    let string: Table = lua.globals().get("string")?;
    let charging = Arc::clone(charge);
    string.set(
        "find",
        lua.create_function(move |lua, args: MultiValue| {
            find_or_match(lua, &args, true, &charging)
        })?,
    )?;
    let charging = Arc::clone(charge);
    string.set(
        "match",
        lua.create_function(move |lua, args: MultiValue| {
            find_or_match(lua, &args, false, &charging)
        })?,
    )?;
    let charging = Arc::clone(charge);
    string.set(
        "gmatch",
        lua.create_function(move |lua, args: MultiValue| gmatch(lua, &args, &charging))?,
    )?;
    let charging = Arc::clone(charge);
    string.set(
        "gsub",
        lua.create_function(move |lua, args: MultiValue| {
            gsub(lua, &args, &charging, memory_bytes)
        })?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each call, run in a stock Lua and in one with this matcher, rendered as text: the values
    /// it returns, or that it failed.
    const CALLS: &[&str] = &[
        r#"("hello world"):find("o")"#,
        r#"("hello world"):find("o", 6)"#,
        r#"("hello world"):find("o", -3)"#,
        r#"("hello world"):find("o", -100)"#,
        r#"("hello world"):find("o", 0)"#,
        r#"("hello world"):find("", 12)"#,
        r#"("hello world"):find("", 13)"#,
        r#"("hello"):find("l+")"#,
        r#"("a.b"):find(".", 1, true)"#,
        r#"("a.b"):find("%.")"#,
        r#"("a+b"):find("+", 1, true)"#,
        r#"("hello"):find("(l)(l)")"#,
        r#"("hello"):find("()ll()")"#,
        r#"("hello"):match("^(h)(.-)(o)$")"#,
        r#"("hello"):match("^ello")"#,
        r#"("hello"):match("ello$")"#,
        r#"("a$b"):match("a$b")"#,
        r#"("key = value"):match("^(%w+)%s*=%s*(%w+)$")"#,
        r#"("THE (quick) fox"):find("%((%a+)%)")"#,
        r#"("f(a(b)c)d"):match("%b()")"#,
        r#"("f(a(b c)d"):match("%b()")"#,
        r#"("THE (quick) fox"):match("%f[%a]%a+", 5)"#,
        r#"("hello world from Lua"):match("%f[%w]%w+$")"#,
        r#"("abcabc"):match("(a)(b)(c)%1%2%3")"#,
        r#"("xyzzy"):match("(z)%1")"#,
        r#"("0x1F, 077"):match("%x+", 3)"#,
        r#"("a1 b2"):match("[%a][%d]")"#,
        r#"("a-z"):match("[a%-z]+")"#,
        r#"("]]x"):match("[]]+")"#,
        r#"("abc"):match("[^a]+")"#,
        r#"("ABCdef"):match("[A-C]+")"#,
        r#"("  trim  "):match("^%s*(.-)%s*$")"#,
        r#"("aaa"):match("a-b")"#,
        r#"("aaab"):match("a-b")"#,
        r#"("aaab"):match("a*")"#,
        r#"("b"):match("a?b")"#,
        r#"("\0x\0"):find("%z", 1)"#,
        r#"("tab\there"):match("%c")"#,
        r#"("p.u!n"):gsub("%p", "")"#,
        r#"("hello world"):gsub("o", "0")"#,
        r#"("hello world"):gsub("o", "0", 1)"#,
        r#"("hello world"):gsub("(%w+)", "<%1>")"#,
        r#"("hello world"):gsub("%w+", "%0 %0")"#,
        r#"("hello"):gsub("", "-")"#,
        r#"("abc"):gsub("%w", "%%")"#,
        r#"("abc"):gsub("b", "%")"#,
        r#"("abc"):gsub("b", "%2")"#,
        r#"("abc"):gsub("()", "%1")"#,
        r#"("$name is $age"):gsub("%$(%w+)", { name = "Ann", age = 7 })"#,
        r#"("$name is $x"):gsub("%$(%w+)", { name = "Ann" })"#,
        r#"("abc"):gsub("%w", function(c) return c:upper() .. "." end)"#,
        r#"("abc"):gsub("%w", function(c) if c == "b" then return false end return 1 end)"#,
        r#"("abc"):gsub("%w", function() return {} end)"#,
        r#"("abc"):gsub("^a", "x")"#,
        r#"("abc"):gsub("x*", "-")"#,
        r#"("abc"):gsub("b", 12)"#,
        r#"("abc"):gsub("b")"#,
        r#"("abc"):find("[a")"#,
        r#"("abc"):find("%")"#,
        r#"("abc"):find("(a")"#,
        r#"("abc"):find("a)")"#,
        r#"("abc"):find("%b")"#,
        r#"("abc"):find("%fa")"#,
        r#"("abc"):find("%1")"#,
        r#"("abc"):find("(a)%2")"#,
        r#"("aa"):find("()%1")"#,
        r#"("xaa"):match("()a%1")"#,
        "(12345):find(34)",
        r#"("abc"):find("b", 1.0)"#,
        r#"("abc"):find(nil)"#,
        r#"string.rep("a", 300):find(string.rep("a?", 300) .. string.rep("a", 300))"#,
        r#"string.rep("(a)", 33):len() and ("a"):rep(40):find(string.rep("(a)", 33))"#,
        r#"gm("hello world from Lua", "%a+")"#,
        r#"gm("k1=v1, k2=v2", "(%w+)=(%w+)")"#,
        r#"gm("abc", "")"#,
        r#"gm("abc", "x*")"#,
        r#"gm("abc", "()")"#,
        r#"gm("abcabc", "b", 3)"#,
        r#"gm("abc", "^a")"#,
    ];

    fn render(lua: &Lua, call: &str) -> String {
        let chunk = format!(
            "local function gm(s, p, i) local out = {{}} \
               for a, b in s:gmatch(p, i) do out[#out + 1] = tostring(a) .. ',' .. tostring(b) end \
               return table.concat(out, ';') end \
             local results = table.pack(pcall(function() return {call} end)) \
             if not results[1] then return 'error' end \
             local out = {{}} \
             for i = 2, results.n do out[#out + 1] = type(results[i]) .. ':' .. tostring(results[i]) end \
             return table.concat(out, ' ')"
        );
        lua.load(&chunk).eval::<String>().unwrap()
    }

    #[test]
    fn it_answers_as_lua_s_own_matcher_does() {
        let stock = Lua::new();
        let ported = Lua::new();
        let free: Charge = Arc::new(|_| Ok(()));
        install(&ported, &free, usize::MAX).unwrap();
        for call in CALLS {
            assert_eq!(render(&ported, call), render(&stock, call), "{call}");
        }
    }

    #[test]
    fn a_substitution_stops_at_the_memory_left() {
        let lua = Lua::new();
        let free: Charge = Arc::new(|_| Ok(()));
        install(&lua, &free, lua.used_memory() + 1024 * 1024).unwrap();
        let error =
            lua.load(r#"return ("x"):rep(1000):gsub("x", ("y"):rep(10000))"#).exec().unwrap_err();
        assert!(error.to_string().contains("not enough memory"), "{error}");
        // One match whose replacement repeats it many times.
        let error =
            lua.load(r#"return ("x"):rep(100000):gsub(".+", ("%0"):rep(100))"#).exec().unwrap_err();
        assert!(error.to_string().contains("not enough memory"), "{error}");
    }

    /// A state whose matcher fails once it has been charged a million steps.
    fn budgeted() -> Lua {
        let lua = Lua::new();
        let charged = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let charge: Charge = Arc::new(move |steps| {
            let total = charged.fetch_add(steps, std::sync::atomic::Ordering::Relaxed) + steps;
            if total > 1_000_000 { Err("spent".to_string()) } else { Ok(()) }
        });
        install(&lua, &charge, usize::MAX).unwrap();
        lua
    }

    #[test]
    fn a_spent_budget_stops_a_match_that_backtracks() {
        for slow in [
            r#"("a"):rep(200000):find(("(.-)"):rep(8) .. "x")"#,
            // A long set costs its length at every position it is tried.
            r#"("a"):rep(20000):find("[" .. ("b"):rep(20000) .. "]*x")"#,
        ] {
            let error = budgeted().load(format!("return {slow}")).exec().unwrap_err();
            assert!(error.to_string().contains("spent"), "{slow}: {error}");
        }
    }
}
