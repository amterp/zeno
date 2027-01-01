//! The text that a list's items are to hold, and which of them do.

use regex::bytes::{Regex, RegexBuilder};
use zeno_lua::host::IoFailure;

use super::lines::Looked;
use super::matches::Matches;
use crate::work::failure;

#[derive(Debug)]
pub(super) struct Filter {
    pub(super) text: Text,
    pub(super) matches: Matches,
    pub(super) looked: Looked,
}

/// Text to find, in whatever case. None can be on one line when it has a line break itself.
#[derive(Debug)]
pub(super) struct Text(Option<Regex>);

impl Filter {
    pub(super) fn new(text: &str) -> Result<Filter, IoFailure> {
        let found = RegexBuilder::new(&regex::escape(text)).case_insensitive(true).build();
        let found =
            found.map_err(|_| failure::said("too_large", "The filter is too long.".to_string()))?;
        Ok(Filter {
            text: Text((!text.contains('\n')).then_some(found)),
            matches: Matches::default(),
            looked: Looked::default(),
        })
    }
}

impl Text {
    pub(super) fn is_in(&self, bytes: &[u8]) -> bool {
        self.0.as_ref().is_some_and(|text| text.is_match(bytes))
    }

    /// Adds each of these whole lines to `matches`. The first one holds the text for certain when
    /// `first_holds`. Gives how many lines were looked at in all.
    pub(super) fn look(&self, lines: &[u8], first_holds: bool, matches: &mut Matches) -> usize {
        let count =
            |bytes: &[u8]| bytes.iter().map(|byte| usize::from(*byte == b'\n')).sum::<usize>();
        let mut from = 0;
        let mut found = first_holds.then_some(0);
        loop {
            if let Some(at) = found {
                matches.skip_to(matches.known() + count(&lines[from..at]));
                matches.push(true);
                let end = lines[at..].iter().position(|byte| *byte == b'\n');
                from = end.map_or(lines.len(), |end| at + end + 1);
            }
            found = self.0.as_ref().and_then(|text| text.find_at(lines, from)).map(|at| at.start());
            if found.is_none() {
                matches.skip_to(matches.known() + count(&lines[from..]));
                return matches.known();
            }
        }
    }
}
