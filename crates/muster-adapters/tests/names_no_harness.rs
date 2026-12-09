//! No crate names a harness (Fencil `harness-catalog`, `harness-wake_socket-and-hook-formats`).
//!
//! What Muster knows about a harness lives in its directory under `extras/harnesses/<id>/`: its
//! manifest, `adapter.toml`, hooks and helpers. Rust holds generic primitives only. This test reads
//! every crate's production source - comments and test code left out, prose in strings allowed -
//! and fails on anything that would be harness knowledge in Rust: an identifier or file named for a
//! harness, a string that is a harness's id or name (what a `match` arm, a comparison or
//! `Command::new` uses) or starts one of its command lines, one of its environment variables, or a
//! key of its hook payloads.
//!
//! The names come from the harnesses themselves - every manifest's `id` and `aliases`, every
//! `adapter.toml`'s `name` and `[wake_socket] environment`, every shipped `hooks.json`'s events and the
//! payload pointers its hooks read - so a harness added to the repo is covered without editing
//! this file.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Files that may name harnesses, each with why. A path here that no longer exists fails the test,
/// so the list cannot outlive what it excuses.
const ALLOWED_FILES: &[(&str, &str)] = &[
    (
        "crates/muster-adapters/src/catalog.rs",
        "compiles in the screen-only manifests of harnesses Muster has no adapter for; detection \
         data vendored from herdr, until they move into harness directories of their own",
    ),
    (
        "crates/muster-detect/src/manifest/region/legacy.toml",
        "the rows behind the standard region names manifests written for older detection engines \
         still use; renaming them changes the manifest format",
    ),
];

/// Crates that never ship, each with why. The test also checks that no other crate depends on one
/// outside `[dev-dependencies]`, so nothing shipped can hide in them.
const TEST_SUPPORT_CRATES: &[(&str, &str)] = &[
    ("conformance", "the conformance corpus's runner, a dev-dependency"),
    ("muster-harness", "the fake agent and test daemon, which run under a harness's name"),
    ("muster-contract", "the GUI contract tier, run by `./dev --contract`"),
    ("muster-perf", "the benchmark tier, run by `./dev --perf`"),
    ("muster-latency", "the latency tier, run by `./dev --latency`"),
];

/// Harness ids that are also ordinary words, each with why. They are exempt as an identifier's word
/// and as a whole string, never as a command line or an environment variable's prefix.
const ORDINARY_WORDS: &[(&str, &str)] = &[(
    "cursor",
    "the terminal's cursor, which the renderer, the keyboard, the message log and the `cursor` \
     config key all have",
)];

/// Hook events that are also ordinary words in Muster's own vocabulary, exempt from the wire rule.
const ORDINARY_WIRE_WORDS: &[(&str, &str)] = &[
    ("Notification", "Muster's own notifications"),
    ("Stop", "a generic verb"),
    ("Interrupt", "a generic verb"),
];

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

// ---------------------------------------------------------------------------------------------
// The names
// ---------------------------------------------------------------------------------------------

/// Everything that names a harness, as the rules below compare it.
#[derive(Debug, Default)]
struct Names {
    /// Single-word ids and aliases, lowercase: an identifier or file holding one as a word names a
    /// harness.
    words: BTreeSet<String>,
    /// Every id, alias and adapter name, lowercase: a string literal that is exactly one names a
    /// harness.
    whole: BTreeSet<String>,
    /// Ids, lowercase: a string literal starting with one and a space is a command line.
    commands: BTreeSet<String>,
    /// SCREAMING_SNAKE prefixes ending `_` (`CODEX_`, `CLAUDE_CODE_`): an environment variable
    /// starting with one is a harness's.
    environment_prefixes: BTreeSet<String>,
    /// Exact environment variable names an adapter declares.
    environment: BTreeSet<String>,
    /// Hook event names and the JSON pointers hooks read out of a harness's payloads.
    wire: BTreeSet<String>,
}

fn names(repo: &Path) -> Names {
    let mut found = Names::default();
    let mut manifests = Vec::new();
    for entry in read_dir(&repo.join("extras/harnesses")) {
        if entry.join("manifest.toml").is_file() {
            manifests.push(entry.join("manifest.toml"));
        }
        let adapter = entry.join("adapter.toml");
        if adapter.is_file() {
            let table = toml_table(&adapter);
            if let Some(name) = table.get("name").and_then(|name| name.as_str()) {
                found.whole.insert(name.to_lowercase());
                found.environment_prefixes.insert(screaming(name));
            }
            let declared = table
                .get("wake_socket")
                .and_then(|wake_socket| wake_socket.get("environment"))
                .and_then(|environment| environment.as_str());
            if let Some(variable) = declared {
                found.environment.insert(variable.to_string());
            }
        }
        for file in files_under(&entry) {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            if file.file_name().is_some_and(|name| name.to_string_lossy().ends_with("hooks.json")) {
                hook_events(&text, &mut found.wire);
            }
            payload_pointers(&text, &mut found.wire);
        }
    }
    manifests.extend(
        read_dir(&repo.join("crates/muster-detect/manifests"))
            .into_iter()
            .filter(|path| path.extension().is_some_and(|extension| extension == "toml")),
    );
    for manifest in manifests {
        let table = toml_table(&manifest);
        let id = table["id"].as_str().unwrap().to_lowercase();
        found.commands.insert(id.clone());
        found.environment_prefixes.insert(screaming(&id));
        let aliases = table.get("aliases").and_then(|aliases| aliases.as_array());
        let aliases = aliases.into_iter().flatten().filter_map(|alias| alias.as_str());
        for name in std::iter::once(id.as_str()).chain(aliases) {
            let name = name.to_lowercase();
            if name.chars().all(|c| c.is_ascii_alphanumeric()) {
                found.words.insert(name.clone());
            }
            found.whole.insert(name);
        }
    }
    let ordinary: BTreeSet<_> = ORDINARY_WIRE_WORDS.iter().map(|(word, _)| *word).collect();
    found.wire.retain(|word| !ordinary.contains(word.as_str()));
    found
}

fn toml_table(path: &Path) -> toml::Table {
    let text = std::fs::read_to_string(path).unwrap();
    text.parse().unwrap_or_else(|error| panic!("{} does not parse: {error}", path.display()))
}

/// `Claude Code` and `claude-code` both become `CLAUDE_CODE_`.
fn screaming(name: &str) -> String {
    let words: Vec<String> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_uppercase)
        .collect();
    format!("{}_", words.join("_"))
}

/// The event names a `hooks.json` registers hooks for: the keys of its `hooks` object.
fn hook_events(text: &str, into: &mut BTreeSet<String>) {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(text) else { return };
    if let Some(hooks) = json.get("hooks").and_then(|hooks| hooks.as_object()) {
        into.extend(hooks.keys().cloned());
    }
}

/// The JSON pointers a hook hands `report --from` or `--from-sum`: where it reads its harness's
/// payload.
fn payload_pointers(text: &str, into: &mut BTreeSet<String>) {
    for (at, _) in text.match_indices("--from") {
        let rest = &text[at..];
        let Some(argument) = rest.split_whitespace().nth(1) else { continue };
        for part in argument.split(',') {
            let pointer = part.split_once('=').map_or(part, |(_, pointer)| pointer);
            let pointer: String = pointer
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '/')
                .collect();
            if pointer.starts_with('/') && pointer.len() > 1 {
                into.insert(pointer);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Reading Rust
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Str(String),
    Punct(char),
}

#[derive(Debug, Clone, PartialEq)]
struct Lexed {
    token: Token,
    line: usize,
}

/// Rust's tokens, without comments, numbers or lifetimes: enough to tell code from prose and to
/// find where an item ends.
fn lex(source: &str) -> Vec<Lexed> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut at = 0;
    let mut line = 1;
    let count_lines =
        |from: usize, to: usize| chars[from..to].iter().filter(|c| **c == '\n').count();
    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied();
        if c == '\n' {
            line += 1;
            at += 1;
        } else if c.is_whitespace() {
            at += 1;
        } else if c == '/' && next == Some('/') {
            while at < chars.len() && chars[at] != '\n' {
                at += 1;
            }
        } else if c == '/' && next == Some('*') {
            let start = at;
            let mut depth = 0;
            while at < chars.len() {
                if chars[at] == '/' && chars.get(at + 1) == Some(&'*') {
                    depth += 1;
                    at += 2;
                } else if chars[at] == '*' && chars.get(at + 1) == Some(&'/') {
                    depth -= 1;
                    at += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    at += 1;
                }
            }
            line += count_lines(start, at);
        } else if let Some((content, end)) = string_at(&chars, at) {
            out.push(Lexed { token: Token::Str(content), line });
            line += count_lines(at, end);
            at = end;
        } else if c == '\'' {
            at = after_quote(&chars, at);
        } else if c.is_ascii_digit() {
            while at < chars.len() && (chars[at].is_ascii_alphanumeric() || chars[at] == '_') {
                at += 1;
            }
        } else if c.is_alphabetic() || c == '_' {
            let start = if c == 'r' && next == Some('#') { at + 2 } else { at };
            at = start;
            while at < chars.len() && (chars[at].is_alphanumeric() || chars[at] == '_') {
                at += 1;
            }
            out.push(Lexed { token: Token::Ident(chars[start..at].iter().collect()), line });
        } else {
            out.push(Lexed { token: Token::Punct(c), line });
            at += 1;
        }
    }
    out
}

/// A string literal starting at `at` - plain, byte, C or raw - with its content and the index
/// after it.
fn string_at(chars: &[char], at: usize) -> Option<(String, usize)> {
    let mut i = at;
    if matches!(chars.get(i), Some('b' | 'c')) {
        i += 1;
    }
    if chars.get(i) == Some(&'r') && matches!(chars.get(i + 1), Some('"' | '#')) {
        i += 1;
        let mut hashes = 0;
        while chars.get(i) == Some(&'#') {
            hashes += 1;
            i += 1;
        }
        if chars.get(i) != Some(&'"') {
            return None;
        }
        i += 1;
        let start = i;
        loop {
            if i >= chars.len() {
                return Some((chars[start..].iter().collect(), chars.len()));
            }
            if chars[i] == '"' && (1..=hashes).all(|k| chars.get(i + k) == Some(&'#')) {
                return Some((chars[start..i].iter().collect(), i + 1 + hashes));
            }
            i += 1;
        }
    }
    if chars.get(i) != Some(&'"') {
        return None;
    }
    i += 1;
    let start = i;
    while i < chars.len() && chars[i] != '"' {
        if chars[i] == '\\' {
            i += 1;
        }
        i += 1;
    }
    Some((chars[start..i.min(chars.len())].iter().collect(), (i + 1).min(chars.len())))
}

/// Past a character literal or a lifetime starting at the quote at `at`.
fn after_quote(chars: &[char], at: usize) -> usize {
    if chars.get(at + 1) == Some(&'\\') {
        let mut i = at + 2;
        while i < chars.len() && chars[i] != '\'' {
            i += 1;
        }
        return i + 1;
    }
    if chars.get(at + 2) == Some(&'\'') {
        return at + 3;
    }
    let mut i = at + 1;
    while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
        i += 1;
    }
    i
}

/// The tokens of production code: every item marked `#[cfg(test)]` or `#[test]` removed, with
/// the names of the modules it declared in other files (`#[cfg(test)] mod tests;`).
fn production(tokens: &[Lexed]) -> (Vec<Lexed>, Vec<String>) {
    let mut kept = Vec::new();
    let mut test_modules = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let Some(end) = attribute_end(tokens, i) else {
            kept.push(tokens[i].clone());
            i += 1;
            continue;
        };
        if !is_test_only(&tokens[i..end]) {
            kept.extend_from_slice(&tokens[i..end]);
            i = end;
            continue;
        }
        let mut j = end;
        while let Some(next) = attribute_end(tokens, j) {
            j = next;
        }
        if let Some(name) = declared_module(&tokens[j..]) {
            test_modules.push(name);
        }
        i = item_end(tokens, j);
    }
    (kept, test_modules)
}

/// Where an outer attribute starting at `at` (`#[...]`) ends.
fn attribute_end(tokens: &[Lexed], at: usize) -> Option<usize> {
    if tokens.get(at)?.token != Token::Punct('#') || tokens.get(at + 1)?.token != Token::Punct('[')
    {
        return None;
    }
    let mut depth = 0;
    for (k, lexed) in tokens.iter().enumerate().skip(at + 1) {
        match lexed.token {
            Token::Punct('[') => depth += 1,
            Token::Punct(']') => {
                depth -= 1;
                if depth == 0 {
                    return Some(k + 1);
                }
            }
            _ => {}
        }
    }
    None
}

fn is_test_only(attribute: &[Lexed]) -> bool {
    let tokens: Vec<&Token> = attribute.iter().map(|lexed| &lexed.token).collect();
    match tokens.get(2) {
        Some(Token::Ident(name)) if name == "test" => tokens.len() == 4,
        Some(Token::Ident(name)) if name == "cfg" => requires_test(&tokens, &mut 4),
        _ => false,
    }
}

/// Whether the cfg predicate starting at `at` holds only when compiling tests, reading past it.
/// `any(test, feature = "x")` also holds in a build that ships, so it does not.
fn requires_test(tokens: &[&Token], at: &mut usize) -> bool {
    let Some(Token::Ident(name)) = tokens.get(*at) else {
        *at += 1;
        return false;
    };
    *at += 1;
    if !matches!(tokens.get(*at), Some(Token::Punct('('))) {
        if matches!(tokens.get(*at), Some(Token::Punct('='))) {
            *at += 2;
        }
        return name == "test";
    }
    *at += 1;
    let mut parts = Vec::new();
    while !matches!(tokens.get(*at), Some(Token::Punct(')')) | None) {
        parts.push(requires_test(tokens, at));
        if matches!(tokens.get(*at), Some(Token::Punct(','))) {
            *at += 1;
        }
    }
    *at += 1;
    match name.as_str() {
        "all" => parts.contains(&true),
        "any" => !parts.is_empty() && !parts.contains(&false),
        _ => false,
    }
}

/// `mod name;` - a module whose body is a file of its own.
fn declared_module(tokens: &[Lexed]) -> Option<String> {
    let mut idents = tokens.iter().map(|lexed| &lexed.token).peekable();
    if idents.next_if_eq(&&Token::Ident("pub".into())).is_some()
        && idents.next_if_eq(&&Token::Punct('(')).is_some()
    {
        while *idents.next()? != Token::Punct(')') {}
    }
    if *idents.next()? != Token::Ident("mod".into()) {
        return None;
    }
    let Token::Ident(name) = idents.next()? else { return None };
    (*idents.next()? == Token::Punct(';')).then(|| name.clone())
}

/// Where the item starting at `at` ends: past its `;` or `,`, or past the block it opens, or
/// before a bracket closing the scope it sits in.
fn item_end(tokens: &[Lexed], at: usize) -> usize {
    let mut depth = 0i32;
    let mut i = at;
    while i < tokens.len() {
        match tokens[i].token {
            Token::Punct('(' | '[' | '{') => depth += 1,
            Token::Punct(')' | ']' | '}') => {
                if depth == 0 {
                    return i;
                }
                depth -= 1;
                if depth == 0 && tokens[i].token == Token::Punct('}') {
                    return i + 1;
                }
            }
            Token::Punct(';' | ',') if depth == 0 => return i + 1,
            _ => {}
        }
        i += 1;
    }
    i
}

// ---------------------------------------------------------------------------------------------
// The rules
// ---------------------------------------------------------------------------------------------

/// `codexBlock`, `CODEX_BLOCK` and `codex_block` are each the words `codex` and `block`.
fn words(identifier: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let chars: Vec<char> = identifier.chars().collect();
    for (k, &c) in chars.iter().enumerate() {
        let boundary = c == '_'
            || !c.is_alphanumeric()
            || (c.is_uppercase()
                && k > 0
                && (chars[k - 1].is_lowercase()
                    || chars.get(k + 1).is_some_and(|next| next.is_lowercase())
                        && chars[k - 1].is_uppercase()));
        if boundary && !word.is_empty() {
            out.push(std::mem::take(&mut word).to_lowercase());
        }
        if c.is_alphanumeric() {
            word.push(c);
        }
    }
    if !word.is_empty() {
        out.push(word.to_lowercase());
    }
    out
}

/// A harness's name as one of the identifier's words, or as several of them run together:
/// `OpenCode` is the words `open` and `code`, and names `opencode`.
fn identifier_names_one(names: &Names, identifier: &str) -> Option<String> {
    let words = words(identifier);
    (0..words.len())
        .flat_map(|start| (start + 1..=words.len()).map(move |end| (start, end)))
        .map(|(start, end)| words[start..end].concat())
        .find(|joined| names.words.contains(joined) && !is_ordinary(joined))
}

fn is_ordinary(word: &str) -> bool {
    ORDINARY_WORDS.iter().any(|(ordinary, _)| *ordinary == word)
}

/// Why a string literal is a harness's, if it is.
fn literal_names_one(names: &Names, literal: &str) -> Option<String> {
    let lower = literal.to_lowercase();
    if names.whole.contains(&lower) && !is_ordinary(&lower) {
        return Some(format!("is the harness name `{literal}`"));
    }
    if let Some(id) = names.commands.iter().find(|id| literal.starts_with(&format!("{id} "))) {
        return Some(format!("starts a `{id}` command line"));
    }
    if names.wire.contains(literal) {
        return Some(format!("is `{literal}` from a harness's hook payload"));
    }
    let variables = literal
        .split(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'))
        .filter(|token| token.contains('_'));
    for variable in variables {
        if names.environment.contains(variable)
            || names.environment_prefixes.iter().any(|prefix| variable.starts_with(prefix.as_str()))
        {
            return Some(format!("holds the harness's environment variable `{variable}`"));
        }
    }
    None
}

/// A literal short enough to quote in a failure: a help text is pages long.
fn quoted(literal: &str) -> String {
    let first_line = literal.lines().next().unwrap_or_default();
    if first_line.len() <= 60 && !literal.contains('\n') {
        return literal.to_string();
    }
    let cut: String = first_line.chars().take(60).collect();
    format!("{cut}...")
}

/// Every place `source` names a harness, by line.
fn violations_in(names: &Names, source: &str) -> (Vec<(usize, String)>, Vec<String>) {
    let (tokens, test_modules) = production(&lex(source));
    let mut found = Vec::new();
    for lexed in &tokens {
        match &lexed.token {
            Token::Ident(identifier) => {
                if let Some(word) = identifier_names_one(names, identifier) {
                    found.push((lexed.line, format!("identifier `{identifier}` holds `{word}`")));
                }
                if names.wire.contains(identifier) {
                    found.push((lexed.line, format!("identifier `{identifier}` is a hook event")));
                }
            }
            Token::Str(literal) => {
                if let Some(why) = literal_names_one(names, literal) {
                    found.push((lexed.line, format!("string \"{}\" {why}", quoted(literal))));
                }
            }
            Token::Punct(_) => {}
        }
    }
    (found, test_modules)
}

/// The files `include_str!`/`include_bytes!` pull into production code, relative to `file`.
fn included(source: &str, file: &Path) -> Vec<PathBuf> {
    let (tokens, _) = production(&lex(source));
    let mut out = Vec::new();
    for window in tokens.windows(4) {
        let [name, bang, open, path] = window else { continue };
        let is_include = matches!(&name.token, Token::Ident(ident)
            if ident == "include_str" || ident == "include_bytes");
        if !is_include || bang.token != Token::Punct('!') || open.token != Token::Punct('(') {
            continue;
        }
        if let Token::Str(path) = &path.token {
            out.push(file.parent().unwrap().join(path));
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// The walk
// ---------------------------------------------------------------------------------------------

fn read_dir(dir: &Path) -> Vec<PathBuf> {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("{} cannot be read: {error}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    entries
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in read_dir(dir) {
        if entry.is_dir() {
            out.extend(files_under(&entry));
        } else {
            out.push(entry);
        }
    }
    out
}

/// A file a `mod name;` in `file` points at.
fn module_files(file: &Path, name: &str) -> [PathBuf; 2] {
    let stem = file.file_stem().unwrap().to_string_lossy();
    let dir = if matches!(stem.as_ref(), "lib" | "main" | "mod") {
        file.parent().unwrap().to_path_buf()
    } else {
        file.with_extension("")
    };
    [dir.join(format!("{name}.rs")), dir.join(name).join("mod.rs")]
}

fn relative(repo: &Path, path: &Path) -> String {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    canonical.strip_prefix(repo).unwrap_or(&canonical).to_string_lossy().into_owned()
}

fn is_prose(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "md" || extension == "proto")
}

/// Every place production Rust, or a file it compiles in, names a harness.
fn violations(repo: &Path, names: &Names) -> Vec<String> {
    let allowed: BTreeSet<&str> = ALLOWED_FILES.iter().map(|(path, _)| *path).collect();
    let support: BTreeSet<&str> = TEST_SUPPORT_CRATES.iter().map(|(name, _)| *name).collect();
    let mut sources = Vec::new();
    for krate in read_dir(&repo.join("crates")) {
        let name = krate.file_name().unwrap().to_string_lossy().into_owned();
        if support.contains(name.as_str()) || !krate.join("Cargo.toml").is_file() {
            continue;
        }
        if krate.join("build.rs").is_file() {
            sources.push(krate.join("build.rs"));
        }
        if krate.join("src").is_dir() {
            sources.extend(
                files_under(&krate.join("src"))
                    .into_iter()
                    .filter(|path| path.extension().is_some_and(|extension| extension == "rs")),
            );
        }
    }
    let mut test_files = BTreeSet::new();
    let mut found = Vec::new();
    let mut compiled_in = BTreeSet::new();
    for file in &sources {
        let source = std::fs::read_to_string(file).unwrap();
        let (_, test_modules) = production(&lex(&source));
        for module in test_modules {
            test_files.extend(module_files(file, &module));
        }
    }
    for file in &sources {
        let path = relative(repo, file);
        if test_files.contains(file) || allowed.contains(path.as_str()) {
            continue;
        }
        let under_src = path.split_once("/src/").map_or(path.as_str(), |(_, rest)| rest);
        for segment in under_src.trim_end_matches(".rs").split('/') {
            if let Some(word) = identifier_names_one(names, segment) {
                found.push(format!("{path}: the file's path holds `{word}`"));
            }
        }
        let source = std::fs::read_to_string(file).unwrap();
        let (lines, _) = violations_in(names, &source);
        found.extend(lines.into_iter().map(|(line, what)| format!("{path}:{line}: {what}")));
        compiled_in.extend(included(&source, file));
    }
    for file in compiled_in {
        let path = relative(repo, &file);
        if is_prose(&file) || allowed.contains(path.as_str()) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        for (k, line) in text.lines().enumerate() {
            let naming = line
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .find_map(|token| identifier_names_one(names, token));
            if let Some(word) = naming {
                found.push(format!("{path}:{}: compiled into Muster and names `{word}`", k + 1));
            }
        }
    }
    found
}

#[test]
fn no_crate_names_a_harness() {
    let repo = repo();
    let names = names(&repo);
    assert!(
        names.words.contains("codex") && !names.wire.is_empty() && !names.environment.is_empty(),
        "the harness names were not found where this test reads them ({names:?}), so it would \
         pass whatever Rust says. Check that extras/harnesses/ still holds manifests, adapters and \
         hooks in the layout this test reads."
    );
    let found = violations(&repo, &names);
    assert!(
        found.is_empty(),
        "Rust names a harness, and what Muster knows about a harness belongs in its directory \
         under extras/harnesses/ (Fencil harness-catalog):\n  {}\n\nMove the behavior into the \
         harness's manifest, adapter.toml or hooks, or make the string prose rather than a name. \
         If a word is a harness id only by coincidence, add it to ORDINARY_WORDS or \
         ORDINARY_WIRE_WORDS here, saying why.",
        found.join("\n  ")
    );
}

#[test]
fn every_exemption_still_excuses_something() {
    let repo = repo();
    for (path, _) in ALLOWED_FILES {
        assert!(repo.join(path).is_file(), "{path} is allowed to name harnesses but is gone");
    }
    let names = names(&repo);
    for (word, _) in ORDINARY_WORDS {
        assert!(names.words.contains(*word), "`{word}` is exempt but is no harness's name");
    }
    for (krate, _) in TEST_SUPPORT_CRATES {
        assert!(repo.join("crates").join(krate).is_dir(), "test-support crate {krate} is gone");
    }
}

/// A crate exempt as test support must not be a dependency of anything that ships, or code in it
/// would reach Muster unread.
#[test]
fn nothing_that_ships_depends_on_a_test_support_crate() {
    let repo = repo();
    let support: BTreeSet<&str> = TEST_SUPPORT_CRATES.iter().map(|(name, _)| *name).collect();
    for krate in read_dir(&repo.join("crates")) {
        let name = krate.file_name().unwrap().to_string_lossy().into_owned();
        if support.contains(name.as_str()) || !krate.join("Cargo.toml").is_file() {
            continue;
        }
        let manifest = toml_table(&krate.join("Cargo.toml"));
        for section in ["dependencies", "build-dependencies"] {
            let Some(dependencies) = manifest.get(section).and_then(|table| table.as_table())
            else {
                continue;
            };
            for dependency in dependencies.keys() {
                assert!(
                    !support.contains(dependency.as_str()),
                    "{name} depends on {dependency} in [{section}], so code in a crate this test \
                     does not read reaches Muster. Make it a [dev-dependencies] entry, or take \
                     {dependency} off TEST_SUPPORT_CRATES."
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The scanner itself
// ---------------------------------------------------------------------------------------------

fn sample_names() -> Names {
    let mut names = Names::default();
    for id in ["codex", "claude", "cursor"] {
        names.words.insert(id.into());
        names.whole.insert(id.into());
        names.commands.insert(id.into());
        names.environment_prefixes.insert(screaming(id));
    }
    names.whole.insert("claude code".into());
    names.environment_prefixes.insert(screaming("Claude Code"));
    names.environment.insert("SPROCKET_WAKE_SOCKET".into());
    names.wire.insert("PreCompact".into());
    names.wire.insert("/context_window/used_percentage".into());
    names
}

fn caught(source: &str) -> Vec<String> {
    violations_in(&sample_names(), source).0.into_iter().map(|(_, what)| what).collect()
}

#[test]
fn a_match_on_an_id_a_function_named_for_one_and_its_variables_are_caught() {
    assert_eq!(caught("match agent { \"codex\" => 1, _ => 2 }").len(), 1);
    assert_eq!(caught("fn claude_wake_socket() {}").len(), 1);
    assert_eq!(caught("struct CodexHooks;").len(), 1);
    assert_eq!(caught("let home = std::env::var(\"CODEX_HOME\");").len(), 1);
    assert_eq!(caught("let s = \"CLAUDE_CODE_MESSAGING_SOCKET\";").len(), 1);
    assert_eq!(caught("Command::new(\"codex plugin add\")").len(), 1);
    assert_eq!(caught("if event == \"PreCompact\" {}").len(), 1);
    assert_eq!(caught("payload.pointer(\"/context_window/used_percentage\")").len(), 1);
    assert_eq!(caught("env::var(\"SPROCKET_WAKE_SOCKET\")").len(), 1);
}

#[test]
fn prose_comments_test_code_and_ordinary_words_pass() {
    let source = r##"
        // Codex reads this; so does claude.
        /* a block comment naming codex /* nested */ still a comment */
        /// Claude Code's hooks call it.
        const HELP: &str = "an agent such as Claude Code or Codex reports its state";
        let raw = r#"a raw string with a " and codex in prose"#;
        let c = 'x'; let q = '"'; fn f<'a>(s: &'a str) {}
        let cursor = screen.cursor();
        #[cfg(test)]
        mod tests { fn codex() { let _ = "claude"; } }
        #[test]
        fn claude_case() { assert_eq!("codex", "codex"); }
        #[cfg(test)]
        impl Codex { fn x() {} }
        #[cfg(not(test))]
        fn real() {}
    "##;
    assert_eq!(caught(source), Vec::<String>::new());
}

#[test]
fn code_a_shipped_build_also_compiles_is_read() {
    assert_eq!(caught("#[cfg(any(test, feature = \"x\"))]\nfn codex() {}").len(), 1);
    assert_eq!(caught("#[cfg(not(test))]\nfn codex() {}").len(), 1);
    assert_eq!(caught("#[cfg(unix)]\nfn codex() {}").len(), 1);
    assert!(caught("#[cfg(all(unix, test))]\nfn codex() {}").is_empty());
    assert!(caught("#[cfg(any(test, all(test, unix)))]\nfn codex() {}").is_empty());
}

#[test]
fn a_name_split_across_an_identifier_s_words_is_caught() {
    let mut names = sample_names();
    names.words.insert("opencode".into());
    let caught = |source| violations_in(&names, source).0.len();
    assert_eq!(caught("struct OpenCode;"), 1);
    assert_eq!(caught("fn open_code_server() {}"), 1);
    assert_eq!(caught("fn open_file() {}"), 0);
}

#[test]
fn production_code_after_a_test_item_is_still_read() {
    let source = "#[cfg(test)]\nmod tests;\n\nfn codex_after() {}\n";
    let (found, modules) = violations_in(&sample_names(), source);
    assert_eq!(modules, ["tests"]);
    assert_eq!(found, [(4, "identifier `codex_after` holds `codex`".to_string())]);
    let fields = "struct S {\n #[cfg(test)]\n codex: u8,\n claude: u8,\n}\n";
    assert_eq!(violations_in(&sample_names(), fields).0.len(), 1);
}

#[test]
fn words_split_every_case_style() {
    assert_eq!(words("codexBlock"), ["codex", "block"]);
    assert_eq!(words("CODEX_BLOCK"), ["codex", "block"]);
    assert_eq!(words("HTTPCodex"), ["http", "codex"]);
    assert_eq!(words("muster-cli"), ["muster", "cli"]);
}

#[test]
fn hooks_name_their_events_and_payload_pointers() {
    let mut wire = BTreeSet::new();
    hook_events(r#"{"hooks": {"PreCompact": [], "Stop": []}}"#, &mut wire);
    payload_pointers(
        r#""command": "report --from context-used=/context_window/used_percentage --from-sum context-tokens=/a/b,/c""#,
        &mut wire,
    );
    let expected = ["/a/b", "/c", "/context_window/used_percentage", "PreCompact", "Stop"];
    assert_eq!(wire.into_iter().collect::<Vec<_>>(), expected);
}
