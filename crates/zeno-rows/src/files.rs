//! What a list of files shows, whoever reads them: a daemon, or a test that keeps them in memory.

use regex::bytes::{Regex, RegexBuilder};

/// An entry of a directory by its name. They are ordered as a list shows them: directories first,
/// then by name, whatever the case.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EntryName {
    // The order of the fields is the order of the entries.
    is_file: bool,
    lowercase: Box<str>,
    name: Box<str>,
}

impl EntryName {
    pub fn new(name: &str, is_directory: bool) -> EntryName {
        let lowercase = name.to_lowercase().into();
        EntryName { is_file: !is_directory, lowercase, name: name.into() }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_directory(&self) -> bool {
        !self.is_file
    }

    /// How much memory the texts take.
    pub fn text_bytes(&self) -> usize {
        self.name.len() + self.lowercase.len()
    }
}

/// The text of a line without its line break. One that was `cut` inside a character ends before it.
pub fn line_text(line: &[u8], cut: bool) -> String {
    let whole = match line.utf8_chunks().last() {
        Some(last) if cut && !last.invalid().is_empty() => {
            &line[..line.len() - last.invalid().len()]
        }
        _ if cut => line,
        _ => line.strip_suffix(b"\r").unwrap_or(line),
    };
    String::from_utf8_lossy(whole).into_owned()
}

/// Text to find in names and lines, in whatever case. It is in none when it has a line break
/// itself.
#[derive(Debug, Clone)]
pub struct Search(Option<Regex>);

impl Search {
    /// Err when the text is too long to look for.
    pub fn new(text: &str) -> Result<Search, String> {
        let found = RegexBuilder::new(&regex::escape(text)).case_insensitive(true).build();
        let found = found.map_err(|_| "The filter is too long.".to_string())?;
        Ok(Search((!text.contains('\n')).then_some(found)))
    }

    pub fn is_in(&self, bytes: &[u8]) -> bool {
        self.0.as_ref().is_some_and(|text| text.is_match(bytes))
    }

    /// Where it next begins, from a place on.
    pub fn next_in(&self, bytes: &[u8], from: usize) -> Option<usize> {
        self.0.as_ref()?.find_at(bytes, from).map(|found| found.start())
    }
}
